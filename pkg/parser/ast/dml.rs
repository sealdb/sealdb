use super::ddl::TableName;
use super::expressions::{ExprNode, WindowSpec};
use crate::format::RestoreCtx;
use sealdb_errno::{Error, Result};

/// Two-table join kind. Full outer / NATURAL / USING stay deferred.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JoinType {
    Inner,
    LeftOuter,
    RightOuter,
    /// Cartesian product; `ON` is omitted on restore. Comma `FROM t1, t2` lowers to this.
    Cross,
    /// Left semi join: emit each left row at most once when any right row matches.
    Semi,
    /// Left anti join: emit each left row when no right row matches.
    Anti,
}

impl JoinType {
    pub fn restore(self) -> &'static str {
        match self {
            JoinType::Inner => "JOIN",
            JoinType::LeftOuter => "LEFT JOIN",
            JoinType::RightOuter => "RIGHT JOIN",
            JoinType::Cross => "CROSS JOIN",
            JoinType::Semi => "LEFT SEMI JOIN",
            JoinType::Anti => "LEFT ANTI JOIN",
        }
    }

    /// MySQL CROSS JOIN has no ON clause; INNER/OUTER/SEMI/ANTI restore `ON`.
    pub fn has_on(self) -> bool {
        !matches!(self, JoinType::Cross)
    }

    /// Semi/anti output the left schema only and must not swap probe/build sides.
    pub fn is_semi_anti(self) -> bool {
        matches!(self, JoinType::Semi | JoinType::Anti)
    }
}

/// One step in a left-deep join chain (FROM / UPDATE / DELETE).
#[derive(Clone, Debug)]
pub struct Join {
    pub left: TableName,
    pub right: TableName,
    pub tp: JoinType,
    pub on: ExprNode,
    /// Columns from `USING (...)`; empty when the join used `ON` / CROSS.
    /// SELECT * coalesces these names (emit left only).
    pub using_cols: Vec<String>,
    /// `NATURAL` join: common columns are resolved against the catalog at plan
    /// time and expanded into `using_cols` + `on` before execution.
    pub natural: bool,
    /// `STRAIGHT_JOIN` — TiDB prefers MergeJoin on ordered PK keys.
    pub straight: bool,
}

/// Bushy join tree for `(t1 ⋈ t2) ⋈ (t3 ⋈ t4)` NestedJoin (TiDB outer join rewrite).
#[derive(Clone, Debug)]
pub enum FromItem {
    Table(TableName),
    Join {
        left: Box<FromItem>,
        right: Box<FromItem>,
        tp: JoinType,
        on: ExprNode,
        /// Columns from `USING (...)`; empty when the join used `ON` / CROSS.
        using_cols: Vec<String>,
        /// `NATURAL` join; expanded into `using_cols` + `on` at plan time.
        natural: bool,
    },
}

impl FromItem {
    pub fn tables(&self) -> Vec<&TableName> {
        match self {
            FromItem::Table(t) => vec![t],
            FromItem::Join { left, right, .. } => {
                let mut out = left.tables();
                out.extend(right.tables());
                out
            }
        }
    }
}

impl Join {
    /// Restore `left JOIN right ON expr`, `left CROSS JOIN right`, or
    /// `left LEFT SEMI/ANTI JOIN right ON expr`.
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        self.left.restore(ctx)?;
        ctx.write_str(" ");
        if self.natural {
            ctx.write_str("NATURAL ");
        }
        ctx.write_str(self.tp.restore());
        ctx.write_str(" ");
        self.right.restore(ctx)?;
        if self.tp.has_on() {
            ctx.write_str(" ON ");
            self.on.restore(ctx)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct SelectField {
    pub expr: ExprNode,
    pub as_name: Option<String>,
    /// Original select-list text (`field.Text()` in TiDB) for projection naming.
    pub orig_text: Option<String>,
    /// Internal output field synthesized by a rewrite; not exposed to callers.
    pub hidden: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SelectLock {
    #[default]
    None,
    /// `SELECT ... FOR SHARE` / `LOCK IN SHARE MODE`.
    ForShare,
    ForUpdate,
}

/// `NOWAIT` / `SKIP LOCKED` after FOR UPDATE or FOR SHARE.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SelectLockWait {
    #[default]
    Block,
    Nowait,
    SkipLocked,
}

/// TiDB `ast.CTE` materialize hint (`AS MATERIALIZED` / `AS NOT MATERIALIZED`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CteMaterialize {
    #[default]
    Default,
    Materialized,
    NotMaterialized,
}

#[derive(Clone, Debug)]
pub struct CommonTableExpression {
    pub name: String,
    pub query: Box<SelectStmt>,
    pub col_name_list: Vec<String>,
    /// Recursive `UNION` / `UNION ALL` arm for `WITH RECURSIVE`.
    pub recursive: Option<(SetOprType, SelectStmt)>,
    /// Additional recursive arms after the first one
    /// (`seed UNION ALL rec1 UNION ALL rec2 …`).
    pub recursive_rest: Vec<(SetOprType, SelectStmt)>,
    /// Non-recursive set-op rest (`UNION` / `EXCEPT` / `INTERSECT`) of the CTE body.
    pub set_rest: Vec<(SetOprType, SelectStmt)>,
    /// `AS MATERIALIZED` / `AS NOT MATERIALIZED`; default leaves planner choice.
    pub materialize: CteMaterialize,
    /// Outer `LIMIT` / `OFFSET` on a recursive CTE body (`… UNION ALL … LIMIT n`).
    pub limit: Option<u64>,
    pub offset: Option<u64>,
    /// Synthetic CTE produced by flattening a derived table
    /// (`FROM (SELECT …) AS x`). View restore inlines these as `(…) AS x`
    /// instead of printing a `WITH` entry.
    pub derived: bool,
    /// Synthetic CTE carrying an expanded view body. Its tables resolve only
    /// against the permanent catalog, so planning the seed hides session
    /// temporary tables even when one shadows a base table by name.
    pub from_view: bool,
}

#[derive(Clone, Debug)]
pub struct WithClause {
    pub is_recursive: bool,
    pub ctes: Vec<CommonTableExpression>,
}

impl WithClause {
    pub fn find(&self, name: &str) -> Option<&CommonTableExpression> {
        self.ctes
            .iter()
            .find(|cte| cte.name.eq_ignore_ascii_case(name))
    }

    pub fn preceding(&self, name: &str) -> Vec<CommonTableExpression> {
        self.ctes
            .iter()
            .take_while(|cte| !cte.name.eq_ignore_ascii_case(name))
            .cloned()
            .collect()
    }

    /// CTE scope visible inside `name`'s body: the body's own nested `WITH`
    /// first (shadows siblings), then preceding sibling CTEs.
    pub fn body_scope(&self, name: &str) -> Option<WithClause> {
        let cte = self.find(name)?;
        let mut scope = cte.query.with.clone().unwrap_or(WithClause {
            is_recursive: self.is_recursive,
            ctes: Vec::new(),
        });
        scope.is_recursive |= self.is_recursive;
        let mut ordered = Vec::new();
        for sibling in self.preceding(name) {
            if scope.find(&sibling.name).is_none() {
                ordered.push(sibling);
            }
        }
        ordered.append(&mut scope.ctes);
        scope.ctes = ordered;
        if scope.ctes.is_empty() {
            None
        } else {
            Some(scope)
        }
    }

    pub fn seed_select(&self, name: &str) -> Result<SelectStmt> {
        let cte = self
            .find(name)
            .ok_or_else(|| Error::unsupported(format!("unknown CTE {name}")))?;
        let mut select = (*cte.query).clone();
        // Nested WITH on the CTE body stays scoped to the seed (may shadow
        // `name`); preceding sibling CTEs are appended unless shadowed.
        if let Some(scope) = self.body_scope(name) {
            select.with = Some(scope);
        }
        // Nested subqueries see the same CTE scope (`EXISTS (… FROM cte1 …)`).
        crate::ast::cte_scope::inherit_cte_scope_in_select(&mut select);
        Ok(select)
    }

    /// Set-operator arms of a CTE body, with the body's nested WITH and
    /// preceding sibling CTEs attached (TiDB scoping: `WITH RECURSIVE cte2 …)
    /// SELECT … UNION SELECT … FROM cte2`).
    pub fn set_rest(&self, name: &str) -> Result<Vec<(SetOprType, SelectStmt)>> {
        let cte = self
            .find(name)
            .ok_or_else(|| Error::unsupported(format!("unknown CTE {name}")))?;
        let scope = self.body_scope(name);
        Ok(cte
            .set_rest
            .iter()
            .map(|(op, select)| {
                let mut select = select.clone();
                if select.with.is_none()
                    && let Some(scope) = &scope
                {
                    select.with = Some(scope.clone());
                }
                crate::ast::cte_scope::inherit_cte_scope_in_select(&mut select);
                (*op, select)
            })
            .collect())
    }

    /// Recursive `UNION` arm of `name` with the body scope attached.
    pub fn recursive_arm(&self, name: &str) -> Result<Option<(SetOprType, SelectStmt)>> {
        let cte = self
            .find(name)
            .ok_or_else(|| Error::unsupported(format!("unknown CTE {name}")))?;
        let Some((op, rec)) = cte.recursive.clone() else {
            return Ok(None);
        };
        let mut rec = rec;
        check_recursive_reference(name, &rec)?;
        if rec.with.is_none()
            && let Some(scope) = self.body_scope(name)
        {
            rec.with = Some(scope);
        }
        crate::ast::cte_scope::inherit_cte_scope_in_select(&mut rec);
        Ok(Some((op, rec)))
    }

    /// All recursive arms of `name` (first arm first), with the body scope
    /// attached. Empty for a non-recursive CTE.
    pub fn recursive_arms(&self, name: &str) -> Result<Vec<(SetOprType, SelectStmt)>> {
        let cte = self
            .find(name)
            .ok_or_else(|| Error::unsupported(format!("unknown CTE {name}")))?;
        let mut arms = Vec::new();
        if let Some((op, rec)) = cte.recursive.clone() {
            arms.push((op, rec));
            arms.extend(cte.recursive_rest.iter().cloned());
        }
        for (_, rec) in arms.iter() {
            check_recursive_reference(name, rec)?;
        }
        let scope = self.body_scope(name);
        for (_, rec) in arms.iter_mut() {
            if rec.with.is_none()
                && let Some(scope) = &scope
            {
                rec.with = Some(scope.clone());
            }
            crate::ast::cte_scope::inherit_cte_scope_in_select(rec);
        }
        Ok(arms)
    }
}

impl CommonTableExpression {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_name(&self.name);
        if !self.col_name_list.is_empty() {
            ctx.write_str(" (");
            for (j, col) in self.col_name_list.iter().enumerate() {
                if j > 0 {
                    ctx.write_str(", ");
                }
                ctx.write_name(col);
            }
            ctx.write_str(")");
        }
        ctx.write_str(match self.materialize {
            CteMaterialize::Materialized => " AS MATERIALIZED (",
            CteMaterialize::NotMaterialized => " AS NOT MATERIALIZED (",
            CteMaterialize::Default => " AS (",
        });
        self.query.restore(ctx)?;
        for (op, select) in &self.set_rest {
            ctx.write_str(" ");
            ctx.write_str(op.restore());
            ctx.write_str(" ");
            select.restore(ctx)?;
        }
        if let Some((op, rec)) = &self.recursive {
            ctx.write_str(" ");
            ctx.write_str(op.restore());
            ctx.write_str(" ");
            rec.restore(ctx)?;
        }
        ctx.write_str(")");
        Ok(())
    }
}

impl WithClause {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("WITH ");
        if self.is_recursive {
            ctx.write_str("RECURSIVE ");
        }
        for (i, cte) in self.ctes.iter().enumerate() {
            if i > 0 {
                ctx.write_str(", ");
            }
            cte.restore(ctx)?;
        }
        ctx.write_str(" ");
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct SelectStmt {
    pub fields: Vec<SelectField>,
    pub from: Option<TableName>,
    /// Left-deep join chain. Empty means a single table (or dual). `joins[i].left`
    /// is the previous right table (or the FROM table for `i == 0`).
    pub joins: Vec<Join>,
    /// When set, overrides `from`+`joins` for bushy NestedJoin plans.
    pub from_item: Option<FromItem>,
    pub selection: Option<ExprNode>,
    pub group_by: Vec<ExprNode>,
    /// `GROUP BY ... WITH ROLLUP` — the executor adds the grand total and, for
    /// each prefix of `group_by`, an extra grouping level.
    pub with_rollup: bool,
    pub having: Option<ExprNode>,
    pub order_by: Vec<ByItem>,
    /// `WINDOW w AS (...)` definitions, kept for validation even when unused.
    pub named_windows: Vec<(String, WindowSpec)>,
    pub limit: Option<u64>,
    pub offset: Option<u64>,
    /// `SELECT DISTINCT` (TiDB HashAgg firstrow rewrite over StreamAgg).
    pub distinct: bool,
    pub lock: SelectLock,
    pub lock_wait: SelectLockWait,
    /// `FOR UPDATE OF t` / `FOR SHARE OF t`: lock only these table aliases.
    pub lock_of: Vec<String>,
    pub with: Option<WithClause>,
    pub text: String,
    /// Synthesized planner scan for an `UPDATE` / `DELETE` child (its `text`
    /// may carry the DML optimizer hints but it is not a user query block).
    pub synthesized: bool,
    /// `SELECT … INTO OUTFILE|DUMPFILE`: the parser bridge strips the clause
    /// (sqlparser has no grammar for it) and records the privilege-gate intent
    /// structurally instead of smuggling a marker alias into the query text.
    pub into_outfile: bool,
}

#[derive(Clone, Debug)]
pub struct ByItem {
    pub expr: ExprNode,
    pub desc: bool,
    /// Synthesized by `ResultReorder` (`tidb_enable_ordered_result_mode`): the
    /// key completes/injects the stable output order rather than an explicit
    /// user `ORDER BY`.
    pub reorder: bool,
}

impl SelectStmt {
    /// All tables named in FROM / JOIN, left to right, without duplicates by pointer identity
    /// of the chain (left of the first join plus each join's right).
    pub fn join_tables(&self) -> Vec<&TableName> {
        if let Some(item) = &self.from_item {
            return item.tables();
        }
        if self.joins.is_empty() {
            return self.from.iter().collect();
        }
        let mut tables = vec![&self.joins[0].left];
        for join in &self.joins {
            tables.push(&join.right);
        }
        tables
    }

    /// Whether any query block reachable from this select references `name`,
    /// including derived tables and subquery expressions. TiDB splits a
    /// `WITH RECURSIVE` body at the first arm that names the CTE at any depth
    /// (`buildRecursiveCTE`).
    pub fn references_table_nested(&self, name: &str) -> bool {
        let mut refs = RecursiveRefs::default();
        collect_recursive_refs(self, name, false, &mut refs);
        refs.count > 0
    }

    /// Whether this query block's own `WITH` defines `name`, hiding the recursive
    /// CTE for the block (`WITH RECURSIVE cte AS (WITH cte AS (…) SELECT …)`).
    pub fn shadows_cte(&self, name: &str) -> bool {
        self.with
            .as_ref()
            .is_some_and(|with| with.find(name).is_some())
    }

    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        self.restore_with_where(ctx, None)
    }

    /// Restore the select, substituting `selection_override` for its own
    /// `WHERE` condition when present. Used by non-transactional DML split
    /// statements, which replace the outer condition without inserting a
    /// sentinel column into the AST.
    pub fn restore_with_where(
        &self,
        ctx: &mut RestoreCtx,
        selection_override: Option<&str>,
    ) -> Result<()> {
        if ctx.in_view() {
            return self.restore_view(ctx, selection_override);
        }
        if ctx.in_bind() {
            // Binding text shares the view renderer's shape (qualified tables,
            // `*` select fields, inlined derived tables) but keeps default
            // expression rendering.
            let before = ctx.cte_name_scope_len();
            let names: Vec<String> = self
                .with
                .as_ref()
                .map(|with| with.ctes.iter().map(|cte| cte.name.clone()).collect())
                .unwrap_or_default();
            ctx.push_cte_names(&names);
            let ctes: Vec<&CommonTableExpression> = self
                .with
                .as_ref()
                .map(|with| with.ctes.iter().collect())
                .unwrap_or_default();
            let restored = self.restore_view_body(ctx, &ctes, selection_override);
            ctx.truncate_cte_names(before);
            return restored;
        }
        if let Some(with) = &self.with {
            with.restore(ctx)?;
        }
        ctx.write_str("SELECT ");
        for (i, field) in self.fields.iter().enumerate() {
            if i > 0 {
                ctx.write_str(",");
            }
            field.expr.restore(ctx)?;
            if let Some(name) = &field.as_name {
                ctx.write_str(" AS ");
                ctx.write_str(name);
            }
        }
        if !self.joins.is_empty() {
            ctx.write_str(" FROM ");
            self.joins[0].restore(ctx)?;
            for join in self.joins.iter().skip(1) {
                ctx.write_str(" ");
                ctx.write_str(join.tp.restore());
                ctx.write_str(" ");
                join.right.restore(ctx)?;
                if join.tp.has_on() {
                    ctx.write_str(" ON ");
                    join.on.restore(ctx)?;
                }
            }
        } else if let Some(from) = &self.from {
            ctx.write_str(" FROM ");
            from.restore(ctx)?;
        }
        if let Some(condition) = selection_override {
            ctx.write_str(" WHERE ");
            ctx.write_str(condition);
        } else if let Some(selection) = &self.selection {
            ctx.write_str(" WHERE ");
            selection.restore(ctx)?;
        }
        if !self.group_by.is_empty() {
            ctx.write_str(" GROUP BY ");
            for (i, expr) in self.group_by.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(",");
                }
                expr.restore(ctx)?;
            }
        }
        if let Some(having) = &self.having {
            ctx.write_str(" HAVING ");
            having.restore(ctx)?;
        }
        if !self.order_by.is_empty() {
            ctx.write_str(" ORDER BY ");
            for (i, item) in self.order_by.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(",");
                }
                item.expr.restore(ctx)?;
                if item.desc {
                    ctx.write_str(" DESC");
                }
            }
        }
        if let Some(limit) = self.limit {
            ctx.write_str(" LIMIT ");
            if let Some(offset) = self.offset {
                ctx.write_str(&format!("{offset},"));
            }
            ctx.write_str(&limit.to_string());
        } else if let Some(offset) = self.offset {
            ctx.write_str(" LIMIT ");
            ctx.write_str(&offset.to_string());
            ctx.write_str(",18446744073709551615");
        }
        match self.lock {
            SelectLock::ForUpdate => ctx.write_str(" FOR UPDATE"),
            SelectLock::ForShare => ctx.write_str(" FOR SHARE"),
            SelectLock::None => {}
        }
        match self.lock_wait {
            SelectLockWait::Nowait => ctx.write_str(" NOWAIT"),
            SelectLockWait::SkipLocked => ctx.write_str(" SKIP LOCKED"),
            SelectLockWait::Block => {}
        }
        Ok(())
    }

    /// TiDB `SHOW CREATE VIEW` rendering of the stored query: schema-qualified
    /// tables, an explicit `AS` alias on every select field, and derived tables
    /// (flattened into CTEs by the bridge) inlined back into the `FROM` clause.
    fn restore_view(&self, ctx: &mut RestoreCtx, selection_override: Option<&str>) -> Result<()> {
        // `WITH` names are visible to their bodies (sibling references) and to
        // the select itself, so restore everything under their scope.
        let before = ctx.cte_name_scope_len();
        let names: Vec<String> = self
            .with
            .as_ref()
            .map(|with| with.ctes.iter().map(|cte| cte.name.clone()).collect())
            .unwrap_or_default();
        ctx.push_cte_names(&names);
        let ctes: Vec<&CommonTableExpression> = self
            .with
            .as_ref()
            .map(|with| with.ctes.iter().collect())
            .unwrap_or_default();
        let restored = self.restore_view_body(ctx, &ctes, selection_override);
        ctx.truncate_cte_names(before);
        restored
    }

    /// `ctes` is the enclosing WITH list used to inline nested derived tables.
    /// When this select is itself a derived CTE body, pass the parent's CTEs so
    /// sibling derived sources stay nested subqueries instead of bare names.
    fn restore_view_body(
        &self,
        ctx: &mut RestoreCtx,
        ctes: &[&CommonTableExpression],
        selection_override: Option<&str>,
    ) -> Result<()> {
        self.restore_view_body_scoped(ctx, ctes, &[], selection_override)
    }

    fn restore_view_body_scoped(
        &self,
        ctx: &mut RestoreCtx,
        ctes: &[&CommonTableExpression],
        inlining: &[&str],
        selection_override: Option<&str>,
    ) -> Result<()> {
        if let Some(with) = &self.with {
            let normal: Vec<&CommonTableExpression> =
                with.ctes.iter().filter(|cte| !cte.derived).collect();
            if !normal.is_empty() {
                ctx.write_str("WITH ");
                if with.is_recursive {
                    ctx.write_str("RECURSIVE ");
                }
                for (i, cte) in normal.iter().enumerate() {
                    if i > 0 {
                        ctx.write_str(", ");
                    }
                    cte.restore(ctx)?;
                }
                ctx.write_str(" ");
            }
        }
        ctx.write_str("SELECT ");
        if self.distinct {
            ctx.write_str("DISTINCT ");
        }
        for (i, field) in self.fields.iter().enumerate() {
            if i > 0 {
                ctx.write_str(",");
            }
            if field.expr.is_star_marker() {
                ctx.write_str("*");
                continue;
            }
            field.expr.restore(ctx)?;
            let alias = field
                .as_name
                .clone()
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| field.expr.name());
            let alias = if alias.is_empty() {
                format!("_{i}")
            } else {
                alias
            };
            ctx.write_str(" AS ");
            ctx.write_name(&alias);
        }
        if !self.joins.is_empty() {
            ctx.write_str(" FROM ");
            self.restore_view_join(ctx, ctes, inlining, self.joins.len() - 1)?;
        } else if let Some(from) = &self.from {
            ctx.write_str(" FROM ");
            restore_view_table_scoped(from, ctx, ctes, inlining)?;
        } else if let Some(item) = &self.from_item {
            ctx.write_str(" FROM ");
            restore_view_from_item_scoped(item, ctx, ctes, inlining)?;
        }
        if let Some(condition) = selection_override {
            ctx.write_str(" WHERE ");
            ctx.write_str(condition);
        } else if let Some(selection) = &self.selection {
            ctx.write_str(" WHERE ");
            selection.restore(ctx)?;
        }
        if !self.group_by.is_empty() {
            ctx.write_str(" GROUP BY ");
            for (i, expr) in self.group_by.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(",");
                }
                expr.restore(ctx)?;
            }
        }
        if let Some(having) = &self.having {
            ctx.write_str(" HAVING ");
            having.restore(ctx)?;
        }
        if !self.order_by.is_empty() {
            ctx.write_str(" ORDER BY ");
            for (i, item) in self.order_by.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(",");
                }
                item.expr.restore(ctx)?;
                if item.desc {
                    ctx.write_str(" DESC");
                }
            }
        }
        if let Some(limit) = self.limit {
            ctx.write_str(" LIMIT ");
            if let Some(offset) = self.offset {
                ctx.write_str(&format!("{offset},"));
            }
            ctx.write_str(&limit.to_string());
        } else if let Some(offset) = self.offset {
            ctx.write_str(" LIMIT ");
            ctx.write_str(&offset.to_string());
            ctx.write_str(",18446744073709551615");
        }
        Ok(())
    }

    /// Left-deep join chain, each nested level parenthesized (TiDB restore of
    /// `ast.Join` wraps the left operand).
    fn restore_view_join(
        &self,
        ctx: &mut RestoreCtx,
        ctes: &[&CommonTableExpression],
        inlining: &[&str],
        i: usize,
    ) -> Result<()> {
        if i > 0 {
            ctx.write_str("(");
            self.restore_view_join(ctx, ctes, inlining, i - 1)?;
            ctx.write_str(")");
        } else {
            restore_view_table_scoped(&self.joins[0].left, ctx, ctes, inlining)?;
        }
        let join = &self.joins[i];
        ctx.write_str(" ");
        if join.natural {
            ctx.write_str("NATURAL ");
        }
        ctx.write_str(join.tp.restore());
        ctx.write_str(" ");
        restore_view_table_scoped(&join.right, ctx, ctes, inlining)?;
        if !join.using_cols.is_empty() {
            ctx.write_str(" USING (");
            for (j, col) in join.using_cols.iter().enumerate() {
                if j > 0 {
                    ctx.write_str(", ");
                }
                ctx.write_name(col);
            }
            ctx.write_str(")");
        } else if join.tp.has_on() {
            ctx.write_str(" ON ");
            join.on.restore(ctx)?;
        }
        Ok(())
    }
}

/// Render one `FROM` / `JOIN` source: a derived table inlined from its
/// synthetic CTE, a plain CTE reference (unqualified), or a physical table.
fn restore_view_table_scoped(
    table: &TableName,
    ctx: &mut RestoreCtx,
    ctes: &[&CommonTableExpression],
    inlining: &[&str],
) -> Result<()> {
    if let Some(cte) = ctes.iter().find(|cte| {
        cte.derived
            && cte.name.eq_ignore_ascii_case(&table.name)
            && !inlining
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&cte.name))
    }) {
        // Inline with the enclosing CTE list so nested derived siblings
        // (`FROM (SELECT … FROM (SELECT …) tb1) tb`) stay nested, instead of
        // collapsing the inner level to a bare `FROM tb1`. Skip names already
        // on the inlining stack to avoid self-referential expand loops.
        let mut nested = inlining.to_vec();
        nested.push(cte.name.as_str());
        ctx.write_str("(");
        cte.query
            .restore_view_body_scoped(ctx, ctes, &nested, None)?;
        for (op, select) in &cte.set_rest {
            ctx.write_str(" ");
            ctx.write_str(op.restore());
            ctx.write_str(" ");
            select.restore_view_body_scoped(ctx, ctes, &nested, None)?;
        }
        ctx.write_str(") AS ");
        ctx.write_name(&cte.name);
        return Ok(());
    }
    if ctes
        .iter()
        .any(|cte| !cte.derived && cte.name.eq_ignore_ascii_case(&table.name))
        || ctx.is_cte_name(&table.name)
    {
        ctx.write_name(&table.name);
        return Ok(());
    }
    table.restore(ctx)
}

fn restore_view_from_item_scoped(
    item: &FromItem,
    ctx: &mut RestoreCtx,
    ctes: &[&CommonTableExpression],
    inlining: &[&str],
) -> Result<()> {
    match item {
        FromItem::Table(table) => restore_view_table_scoped(table, ctx, ctes, inlining),
        FromItem::Join {
            left,
            right,
            tp,
            on,
            using_cols,
            natural,
        } => {
            ctx.write_str("(");
            restore_view_from_item_scoped(left, ctx, ctes, inlining)?;
            ctx.write_str(" ");
            if *natural {
                ctx.write_str("NATURAL ");
            }
            ctx.write_str(tp.restore());
            ctx.write_str(" ");
            restore_view_from_item_scoped(right, ctx, ctes, inlining)?;
            if !using_cols.is_empty() {
                ctx.write_str(" USING (");
                for (i, col) in using_cols.iter().enumerate() {
                    if i > 0 {
                        ctx.write_str(", ");
                    }
                    ctx.write_name(col);
                }
                ctx.write_str(")");
            } else if tp.has_on() {
                ctx.write_str(" ON ");
                on.restore(ctx)?;
            }
            ctx.write_str(")");
            Ok(())
        }
    }
}

#[derive(Clone, Debug)]
pub struct InsertStmt {
    /// Statement text as restored by the parser (keeps optimizer hints).
    pub text: String,
    pub table: TableName,
    /// `INSERT IGNORE`: duplicate-key / partition-mismatch errors become warnings.
    pub ignore: bool,
    /// `REPLACE INTO`: conflicting rows are deleted before the new row is written.
    pub replace: bool,
    /// `INSERT INTO t PARTITION (p0, p1) ...` — target partition names.
    pub partitions: Vec<String>,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<ExprNode>>,
    pub select: Option<Box<SelectStmt>>,
    /// `INSERT … SELECT … UNION …` body (mutually exclusive with `select`).
    pub select_set: Option<Box<SetOprStmt>>,
    pub with: Option<WithClause>,
    /// `ON DUPLICATE KEY UPDATE col = expr, ...`
    pub on_duplicate: Vec<Assignment>,
}

impl InsertStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        self.restore_inner(ctx, None)
    }

    /// Restore the insert, substituting `condition` for the `WHERE` clause of
    /// its `SELECT` source. Used by non-transactional DML split statements.
    pub fn restore_with_select_where(&self, ctx: &mut RestoreCtx, condition: &str) -> Result<()> {
        self.restore_inner(ctx, Some(condition))
    }

    fn restore_inner(&self, ctx: &mut RestoreCtx, select_where: Option<&str>) -> Result<()> {
        if let Some(with) = &self.with {
            with.restore(ctx)?;
        }
        ctx.write_str(if self.replace {
            "REPLACE INTO "
        } else if self.ignore {
            "INSERT IGNORE INTO "
        } else {
            "INSERT INTO "
        });
        self.table.restore(ctx)?;
        if !self.partitions.is_empty() {
            ctx.write_str(" PARTITION (");
            for (i, name) in self.partitions.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(",");
                }
                ctx.write_name(name);
            }
            ctx.write_str(")");
        }
        if !self.columns.is_empty() {
            ctx.write_str(" (");
            for (i, col) in self.columns.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(",");
                }
                ctx.write_name(col);
            }
            ctx.write_str(")");
        }
        if let Some(select) = &self.select {
            ctx.write_str(" ");
            select.restore_with_where(ctx, select_where)?;
            self.restore_on_duplicate(ctx)?;
            return Ok(());
        }
        if let Some(set) = &self.select_set {
            ctx.write_str(" ");
            set.restore(ctx)?;
            self.restore_on_duplicate(ctx)?;
            return Ok(());
        }
        ctx.write_str(" VALUES ");
        for (i, row) in self.rows.iter().enumerate() {
            if i > 0 {
                ctx.write_str(",");
            }
            ctx.write_str("(");
            for (j, expr) in row.iter().enumerate() {
                if j > 0 {
                    ctx.write_str(",");
                }
                expr.restore(ctx)?;
            }
            ctx.write_str(")");
        }
        self.restore_on_duplicate(ctx)
    }

    /// `ON DUPLICATE KEY UPDATE col = expr, ...` (after the source rows).
    fn restore_on_duplicate(&self, ctx: &mut RestoreCtx) -> Result<()> {
        if self.on_duplicate.is_empty() {
            return Ok(());
        }
        ctx.write_str(" ON DUPLICATE KEY UPDATE ");
        for (i, assignment) in self.on_duplicate.iter().enumerate() {
            if i > 0 {
                ctx.write_str(",");
            }
            assignment.restore(ctx)?;
        }
        Ok(())
    }
}

/// One `SET col = expr` item. `table` is set for qualified `t1.col` in UPDATE JOIN.
#[derive(Clone, Debug)]
pub struct Assignment {
    pub table: Option<String>,
    pub column: String,
    pub expr: ExprNode,
}

impl Assignment {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        if let Some(table) = &self.table {
            ctx.write_name(table);
            ctx.write_str(".");
        }
        ctx.write_name(&self.column);
        ctx.write_str("=");
        self.expr.restore(ctx)
    }
}

/// `UPDATE` statement. `join` is `Some` for `UPDATE t1 JOIN t2 ON ... SET ...`.
/// ORDER BY / LIMIT are single-table only (MySQL forbids them on multi-table UPDATE).
#[derive(Clone, Debug)]
pub struct UpdateStmt {
    /// Statement text as restored by the parser (keeps optimizer hints).
    pub text: String,
    /// MySQL `UPDATE IGNORE`: conflicting rows warn (`1062`) instead of failing.
    pub ignore: bool,
    pub table: TableName,
    pub join: Option<Join>,
    /// Third and later tables of a flattened `t1, t2, t3` / join chain.
    pub additional_joins: Vec<Join>,
    /// Aliases of derived/comma-rewritten sides: assigning to them is 1288.
    pub derived_tables: Vec<String>,
    pub list: Vec<Assignment>,
    pub selection: Option<ExprNode>,
    pub order_by: Vec<ByItem>,
    pub limit: Option<u64>,
    pub with: Option<WithClause>,
    /// VIEW `WITH CHECK OPTION` predicate; evaluated on the post-update row.
    pub check_option_where: Option<ExprNode>,
    /// Qualified view name for CHECK OPTION error text (`db.v`).
    pub check_option_view: Option<String>,
}

impl UpdateStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        self.restore_with_where(ctx, None)
    }

    /// Restore the update, substituting `selection_override` for its `WHERE`
    /// condition when present (non-transactional DML split statements).
    pub fn restore_with_where(
        &self,
        ctx: &mut RestoreCtx,
        selection_override: Option<&str>,
    ) -> Result<()> {
        if let Some(with) = &self.with {
            with.restore(ctx)?;
        }
        ctx.write_str("UPDATE ");
        if self.ignore {
            ctx.write_str("IGNORE ");
        }
        restore_table_join(ctx, &self.table, self.join.as_ref())?;
        for join in &self.additional_joins {
            ctx.write_str(" JOIN ");
            join.right.restore(ctx)?;
            ctx.write_str(" ON ");
            join.on.restore(ctx)?;
        }
        ctx.write_str(" SET ");
        for (i, item) in self.list.iter().enumerate() {
            if i > 0 {
                ctx.write_str(",");
            }
            item.restore(ctx)?;
        }
        if let Some(condition) = selection_override {
            ctx.write_str(" WHERE ");
            ctx.write_str(condition);
        } else if let Some(selection) = &self.selection {
            ctx.write_str(" WHERE ");
            selection.restore(ctx)?;
        }
        restore_order_limit(ctx, &self.order_by, self.limit)
    }
}

/// TiDB `ast.LoadDataStmt` (MVB: INFILE + field/line terminators + column list).
#[derive(Clone, Debug)]
pub struct LoadDataStmt {
    pub local: bool,
    pub path: String,
    pub table: TableName,
    pub fields_terminated_by: String,
    pub lines_terminated_by: String,
    pub ignore_lines: u64,
    pub columns: Vec<String>,
}

impl LoadDataStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("LOAD DATA ");
        if self.local {
            ctx.write_str("LOCAL ");
        }
        ctx.write_str("INFILE ");
        ctx.write_str(&format!("'{}'", self.path.replace('\'', "''")));
        ctx.write_str(" INTO TABLE ");
        self.table.restore(ctx)?;
        if self.fields_terminated_by != "\t" {
            ctx.write_str(" FIELDS TERMINATED BY ");
            ctx.write_str(&format!(
                "'{}'",
                self.fields_terminated_by.replace('\'', "''")
            ));
        }
        if self.lines_terminated_by != "\n" {
            ctx.write_str(" LINES TERMINATED BY ");
            ctx.write_str(&format!(
                "'{}'",
                self.lines_terminated_by.replace('\'', "''")
            ));
        }
        if self.ignore_lines > 0 {
            ctx.write_str(&format!(" IGNORE {} LINES", self.ignore_lines));
        }
        if !self.columns.is_empty() {
            ctx.write_str(" (");
            for (i, col) in self.columns.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(",");
                }
                ctx.write_name(col);
            }
            ctx.write_str(")");
        }
        Ok(())
    }
}

/// `DELETE` statement. `tables` is the delete list (`DELETE t1, t2 FROM ...`);
/// empty means delete `table`. `join` is the FROM/USING join.
#[derive(Clone, Debug)]
pub struct DeleteStmt {
    /// Statement text as restored by the parser (keeps optimizer hints).
    pub text: String,
    /// MySQL `DELETE IGNORE`: truncation warnings replace errors.
    pub ignore: bool,
    pub table: TableName,
    pub tables: Vec<TableName>,
    pub join: Option<Join>,
    /// Third and later tables of a flattened `t1 JOIN t2 JOIN t3` chain.
    pub additional_joins: Vec<Join>,
    pub selection: Option<ExprNode>,
    pub order_by: Vec<ByItem>,
    pub limit: Option<u64>,
    pub with: Option<WithClause>,
}

impl DeleteStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        self.restore_with_where(ctx, None)
    }

    /// Restore the delete, substituting `selection_override` for its `WHERE`
    /// condition when present (non-transactional DML split statements).
    pub fn restore_with_where(
        &self,
        ctx: &mut RestoreCtx,
        selection_override: Option<&str>,
    ) -> Result<()> {
        if let Some(with) = &self.with {
            with.restore(ctx)?;
        }
        ctx.write_str("DELETE ");
        if self.ignore {
            ctx.write_str("IGNORE ");
        }
        if self.tables.is_empty() {
            ctx.write_str("FROM ");
            restore_table_join(ctx, &self.table, self.join.as_ref())?;
        } else {
            for (i, table) in self.tables.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(",");
                }
                // Delete targets name table factors by alias, so a missing schema
                // must stay unqualified even when the restore context qualifies
                // default table names (batch/binding restore).
                if let Some(schema) = table.schema.as_deref().filter(|s| !s.is_empty()) {
                    ctx.write_name(schema);
                    ctx.write_str(".");
                }
                ctx.write_name(&table.name);
            }
            ctx.write_str(" FROM ");
            restore_table_join(ctx, &self.table, self.join.as_ref())?;
            for join in &self.additional_joins {
                ctx.write_str(" JOIN ");
                join.right.restore(ctx)?;
                ctx.write_str(" ON ");
                join.on.restore(ctx)?;
            }
        }
        if let Some(condition) = selection_override {
            ctx.write_str(" WHERE ");
            ctx.write_str(condition);
        } else if let Some(selection) = &self.selection {
            ctx.write_str(" WHERE ");
            selection.restore(ctx)?;
        }
        restore_order_limit(ctx, &self.order_by, self.limit)
    }
}

/// Restore `t` or `t1 JOIN t2 ON ...` / `t1 CROSS JOIN t2` for DML.
fn restore_table_join(ctx: &mut RestoreCtx, table: &TableName, join: Option<&Join>) -> Result<()> {
    if let Some(join) = join {
        join.restore(ctx)
    } else {
        table.restore(ctx)
    }
}

fn restore_order_limit(
    ctx: &mut RestoreCtx,
    order_by: &[ByItem],
    limit: Option<u64>,
) -> Result<()> {
    if !order_by.is_empty() {
        ctx.write_str(" ORDER BY ");
        for (i, item) in order_by.iter().enumerate() {
            if i > 0 {
                ctx.write_str(",");
            }
            item.expr.restore(ctx)?;
            if item.desc {
                ctx.write_str(" DESC");
            }
        }
    }
    if let Some(limit) = limit {
        ctx.write_str(" LIMIT ");
        ctx.write_str(&limit.to_string());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub enum SetOprType {
    Union,
    UnionAll,
    Except,
    ExceptAll,
    Intersect,
    IntersectAll,
}

impl SetOprType {
    pub fn restore(self) -> &'static str {
        match self {
            SetOprType::Union => "UNION",
            SetOprType::UnionAll => "UNION ALL",
            SetOprType::Except => "EXCEPT",
            SetOprType::ExceptAll => "EXCEPT ALL",
            SetOprType::Intersect => "INTERSECT",
            SetOprType::IntersectAll => "INTERSECT ALL",
        }
    }

    pub fn is_distinct(self) -> bool {
        matches!(
            self,
            SetOprType::Union | SetOprType::Except | SetOprType::Intersect
        )
    }
}

#[derive(Clone, Debug)]
pub struct SetOprStmt {
    pub first: SelectStmt,
    pub rest: Vec<(SetOprType, SelectStmt)>,
    pub order_by: Vec<ByItem>,
    pub limit: Option<u64>,
    pub offset: Option<u64>,
    pub with: Option<WithClause>,
    pub text: String,
}

impl SetOprStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        if let Some(with) = &self.with {
            with.restore(ctx)?;
        }
        self.first.restore(ctx)?;
        for (op, select) in &self.rest {
            ctx.write_str(" ");
            ctx.write_str(op.restore());
            ctx.write_str(" ");
            select.restore(ctx)?;
        }
        if !self.order_by.is_empty() {
            ctx.write_str(" ORDER BY ");
            for (i, item) in self.order_by.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(",");
                }
                item.expr.restore(ctx)?;
                if item.desc {
                    ctx.write_str(" DESC");
                }
            }
        }
        if let Some(limit) = self.limit {
            ctx.write_str(" LIMIT ");
            if let Some(offset) = self.offset {
                ctx.write_str(&format!("{offset},"));
            }
            ctx.write_str(&limit.to_string());
        } else if let Some(offset) = self.offset {
            ctx.write_str(" LIMIT ");
            ctx.write_str(&offset.to_string());
            ctx.write_str(",18446744073709551615");
        }
        Ok(())
    }
}

/// TiDB `ast.ResultSetNode`: a SELECT or set operation usable as a subquery
/// (EXISTS / IN / scalar / ANY|ALL).
#[derive(Clone, Debug)]
pub enum ResultSetNode {
    Select(SelectStmt),
    SetOpr(SetOprStmt),
}

impl ResultSetNode {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        match self {
            ResultSetNode::Select(select) => select.restore(ctx),
            ResultSetNode::SetOpr(set) => set.restore(ctx),
        }
    }

    /// Semi-join rewrite only applies to a single SELECT inner.
    pub fn as_select(&self) -> Option<&SelectStmt> {
        match self {
            ResultSetNode::Select(select) => Some(select),
            ResultSetNode::SetOpr(_) => None,
        }
    }

    /// True when any SELECT arm has a JOIN chain.
    pub fn has_join(&self) -> bool {
        self.selects().iter().any(|select| !select.joins.is_empty())
    }

    /// SELECT arms: the statement itself, or first + rest of a set op.
    pub fn selects(&self) -> Vec<&SelectStmt> {
        match self {
            ResultSetNode::Select(select) => vec![select],
            ResultSetNode::SetOpr(set) => {
                let mut out = Vec::with_capacity(set.rest.len() + 1);
                out.push(&set.first);
                out.extend(set.rest.iter().map(|(_, select)| select));
                out
            }
        }
    }

    /// Cap LIMIT at `n` on the outer query (EXISTS only needs one row).
    pub fn cap_limit(&mut self, n: u64) {
        match self {
            ResultSetNode::Select(select) => {
                select.limit = Some(select.limit.unwrap_or(n).min(n));
            }
            ResultSetNode::SetOpr(set) => {
                set.limit = Some(set.limit.unwrap_or(n).min(n));
            }
        }
    }
}

/// TiDB `checkRecursiveCTE` (errno 3577): inside the recursive part of a
/// recursive CTE the CTE table may be referenced exactly once, at the top
/// level of the query block — never twice, and never inside a subquery.
fn check_recursive_reference(name: &str, select: &SelectStmt) -> Result<()> {
    let mut refs = RecursiveRefs::default();
    collect_recursive_refs(select, name, false, &mut refs);
    if refs.count > 1 || refs.in_subquery {
        return Err(Error::new(
            sealdb_errno::ERR_INVALID_REQUIRES_SINGLE_REFERENCE,
            format!(
                "In recursive query block of Recursive Common Table Expression '{name}', the recursive table must be referenced only once, and not in any subquery"
            ),
        ));
    }
    if refs.forbidden_join_order {
        return Err(Error::new(
            sealdb_errno::ERR_CTE_RECURSIVE_FORBIDDEN_JOIN_ORDER,
            format!(
                "In recursive query block of Recursive Common Table Expression '{name}', the recursive table must neither be in the right argument of a LEFT JOIN, nor be forced to be non-first with join order hints"
            ),
        ));
    }
    Ok(())
}

#[derive(Default)]
struct RecursiveRefs {
    /// References to the CTE table in the recursive part.
    count: usize,
    /// At least one of them sits inside a subquery.
    in_subquery: bool,
    /// The CTE table is the right argument of a LEFT JOIN (errno 3576).
    forbidden_join_order: bool,
}

impl RecursiveRefs {
    fn note(&mut self, in_subquery: bool) {
        self.count += 1;
        self.in_subquery |= in_subquery;
    }
}

fn collect_recursive_refs(
    select: &SelectStmt,
    name: &str,
    in_subquery: bool,
    refs: &mut RecursiveRefs,
) {
    // A `WITH` in this block that defines the same name shadows the CTE for the
    // whole block (TiDB resolves the innermost definition first), so its
    // references are not recursive references.
    if select
        .with
        .as_ref()
        .is_some_and(|with| with.find(name).is_some())
    {
        return;
    }
    for table in select.join_tables() {
        // `db.cte` names a real table, never the CTE.
        if table.schema.is_none() && table.resolve_name().eq_ignore_ascii_case(name) {
            refs.note(in_subquery);
        }
    }
    for join in &select.joins {
        collect_expr_recursive_refs(&join.on, name, refs);
    }
    // TiDB errno 3576: the recursive table cannot be the right side of a LEFT
    // JOIN (`… from t left join cte on …`); join-order hints are not modelled.
    if let Some(item) = &select.from_item {
        collect_left_join_refs(item, name, refs);
    } else {
        for join in &select.joins {
            if matches!(join.tp, JoinType::LeftOuter)
                && join.right.schema.is_none()
                && join.right.resolve_name().eq_ignore_ascii_case(name)
            {
                refs.forbidden_join_order = true;
            }
        }
    }
    for field in &select.fields {
        collect_expr_recursive_refs(&field.expr, name, refs);
    }
    if let Some(selection) = &select.selection {
        collect_expr_recursive_refs(selection, name, refs);
    }
    for group in &select.group_by {
        collect_expr_recursive_refs(group, name, refs);
    }
    if let Some(having) = &select.having {
        collect_expr_recursive_refs(having, name, refs);
    }
    for item in &select.order_by {
        collect_expr_recursive_refs(&item.expr, name, refs);
    }
    // Derived tables are lowered to `with` entries; a reference inside one is
    // "in any subquery" (`… union select * from (select * from cte) c1`).
    if let Some(with) = &select.with {
        for cte in &with.ctes {
            let nested = in_subquery || cte.derived;
            collect_recursive_refs(&cte.query, name, nested, refs);
            for (_, arm) in &cte.set_rest {
                collect_recursive_refs(arm, name, nested, refs);
            }
            if let Some((_, rec)) = &cte.recursive {
                collect_recursive_refs(rec, name, nested, refs);
            }
            for (_, arm) in &cte.recursive_rest {
                collect_recursive_refs(arm, name, nested, refs);
            }
        }
    }
}

/// Flag refs to `name` that sit in the right argument of a `LEFT JOIN`.
fn collect_left_join_refs(item: &FromItem, name: &str, refs: &mut RecursiveRefs) {
    let FromItem::Join {
        left, right, tp, ..
    } = item
    else {
        return;
    };
    if matches!(tp, JoinType::LeftOuter)
        && right
            .tables()
            .iter()
            .any(|table| table.schema.is_none() && table.resolve_name().eq_ignore_ascii_case(name))
    {
        refs.forbidden_join_order = true;
    }
    collect_left_join_refs(left, name, refs);
    collect_left_join_refs(right, name, refs);
}

fn collect_result_set_recursive_refs(node: &ResultSetNode, name: &str, refs: &mut RecursiveRefs) {
    match node {
        ResultSetNode::Select(select) => collect_recursive_refs(select, name, true, refs),
        ResultSetNode::SetOpr(set) => {
            collect_recursive_refs(&set.first, name, true, refs);
            for (_, select) in &set.rest {
                collect_recursive_refs(select, name, true, refs);
            }
            if let Some(with) = &set.with {
                for cte in &with.ctes {
                    collect_recursive_refs(&cte.query, name, true, refs);
                    for (_, arm) in &cte.set_rest {
                        collect_recursive_refs(arm, name, true, refs);
                    }
                }
            }
        }
    }
}

fn collect_expr_recursive_refs(expr: &ExprNode, name: &str, refs: &mut RecursiveRefs) {
    match expr {
        ExprNode::Value(_) | ExprNode::Column(_) => {}
        ExprNode::Binary(bin) => {
            collect_expr_recursive_refs(&bin.left, name, refs);
            collect_expr_recursive_refs(&bin.right, name, refs);
        }
        ExprNode::Unary(unary) => collect_expr_recursive_refs(&unary.expr, name, refs),
        ExprNode::Func(func) => {
            for arg in &func.args {
                collect_expr_recursive_refs(arg, name, refs);
            }
        }
        ExprNode::Cast(cast) => collect_expr_recursive_refs(&cast.expr, name, refs),
        ExprNode::InList(list) => {
            collect_expr_recursive_refs(&list.expr, name, refs);
            for item in &list.list {
                collect_expr_recursive_refs(item, name, refs);
            }
        }
        ExprNode::Between(between) => {
            collect_expr_recursive_refs(&between.expr, name, refs);
            collect_expr_recursive_refs(&between.low, name, refs);
            collect_expr_recursive_refs(&between.high, name, refs);
        }
        ExprNode::Like(like) => {
            collect_expr_recursive_refs(&like.expr, name, refs);
            collect_expr_recursive_refs(&like.pattern, name, refs);
        }
        ExprNode::IsNull(is_null) => collect_expr_recursive_refs(&is_null.expr, name, refs),
        ExprNode::Case(case) => {
            if let Some(operand) = &case.operand {
                collect_expr_recursive_refs(operand, name, refs);
            }
            for (when, then) in &case.when_then {
                collect_expr_recursive_refs(when, name, refs);
                collect_expr_recursive_refs(then, name, refs);
            }
            if let Some(else_expr) = &case.else_expr {
                collect_expr_recursive_refs(else_expr, name, refs);
            }
        }
        ExprNode::Row(row) => {
            for item in &row.exprs {
                collect_expr_recursive_refs(item, name, refs);
            }
        }
        ExprNode::Window(window) => {
            for arg in &window.args {
                collect_expr_recursive_refs(arg, name, refs);
            }
            for part in &window.spec.partition_by {
                collect_expr_recursive_refs(part, name, refs);
            }
            for item in &window.spec.order_by {
                collect_expr_recursive_refs(&item.expr, name, refs);
            }
        }
        // Subquery expressions: any reference inside counts as "in a subquery".
        ExprNode::Exists(exists) => collect_result_set_recursive_refs(&exists.query, name, refs),
        ExprNode::InSubquery(sub) => {
            collect_expr_recursive_refs(&sub.expr, name, refs);
            collect_result_set_recursive_refs(&sub.query, name, refs);
        }
        ExprNode::ScalarSubquery(sub) => collect_result_set_recursive_refs(&sub.query, name, refs),
        ExprNode::QuantifiedCmp(cmp) => {
            collect_expr_recursive_refs(&cmp.expr, name, refs);
            collect_result_set_recursive_refs(&cmp.query, name, refs);
        }
    }
}

#[cfg(test)]
mod recursive_ref_tests {
    use crate::Parser;
    use crate::ast::Statement;

    fn arm_error(sql: &str) -> Option<i32> {
        let stmt = Parser::new().parse_one_stmt(sql).expect("parse");
        let Statement::Select(select) = stmt else {
            panic!("expected SELECT");
        };
        let with = select.with.expect("with clause");
        with.recursive_arm("cte").err().map(|err| err.code)
    }

    /// Lowering rejects a bad seed/recursive split before planning.
    fn parse_error(sql: &str) -> Option<i32> {
        Parser::new().parse_one_stmt(sql).err().map(|err| err.code)
    }

    #[test]
    fn single_reference_is_allowed() {
        assert_eq!(
            arm_error(
                "with recursive cte(n) as (select 1 union select n + 1 from cte where n < 3) select * from cte"
            ),
            None
        );
    }

    #[test]
    fn second_reference_is_3577() {
        assert_eq!(
            arm_error(
                "with recursive cte(n) as (select 1 union select * from cte, cte c1) select * from cte"
            ),
            Some(sealdb_errno::ERR_INVALID_REQUIRES_SINGLE_REFERENCE)
        );
    }

    #[test]
    fn reference_in_derived_table_is_3577() {
        assert_eq!(
            arm_error(
                "with recursive cte(n) as (select 1 union select * from (select * from cte) c1) select * from cte"
            ),
            Some(sealdb_errno::ERR_INVALID_REQUIRES_SINGLE_REFERENCE)
        );
    }

    #[test]
    fn seed_must_be_non_recursive() {
        assert_eq!(
            parse_error(
                "with recursive cte(n) as (select * from cte union select * from cte) select * from cte"
            ),
            Some(sealdb_errno::ERR_CTE_RECURSIVE_REQUIRES_NONRECURSIVE_FIRST)
        );
        // A block after the recursive part that skips the CTE is 3574 too.
        assert_eq!(
            parse_error(
                "with recursive cte(n) as (select 1 intersect select 2 union select * from cte union select 1) select * from cte"
            ),
            Some(sealdb_errno::ERR_CTE_RECURSIVE_REQUIRES_NONRECURSIVE_FIRST)
        );
    }

    #[test]
    fn non_union_between_seed_and_recursive_is_1235() {
        for sql in [
            "with recursive cte(n) as (select 1 intersect select * from cte) select * from cte",
            "with recursive cte(n) as (select 1 union select 1 intersect select * from cte) select * from cte",
            "with recursive cte(n) as (select 1 except select * from cte) select * from cte",
            "with recursive cte(n) as (select 1 union select 1 except select * from cte) select * from cte",
        ] {
            assert_eq!(
                parse_error(sql),
                Some(sealdb_errno::ERR_UNSUPPORTED),
                "{sql}"
            );
        }
    }

    #[test]
    fn left_join_right_side_is_3576() {
        assert_eq!(
            arm_error(
                "with recursive cte(n) as (select 1 union select * from t left join cte on t.a = cte.n) select * from cte"
            ),
            Some(sealdb_errno::ERR_CTE_RECURSIVE_FORBIDDEN_JOIN_ORDER)
        );
        // The CTE on the left of the join is fine.
        assert_eq!(
            arm_error(
                "with recursive cte(n) as (select 1 union select * from cte left join t on t.a = cte.n) select * from cte"
            ),
            None
        );
    }

    #[test]
    fn reference_in_subquery_expression_is_3577() {
        assert_eq!(
            arm_error(
                "with recursive cte(n) as (select 1 union select n + 1 from cte where n in (select n from cte)) select * from cte"
            ),
            Some(sealdb_errno::ERR_INVALID_REQUIRES_SINGLE_REFERENCE)
        );
    }
}

#[cfg(test)]
mod selection_override_tests {
    use crate::Parser;
    use crate::ast::Statement;
    use crate::format::RestoreCtx;

    fn restored(sql: &str, condition: &str) -> String {
        let stmt = Parser::new().parse_one_stmt(sql).expect("parse");
        let mut ctx = RestoreCtx::new_batch("test");
        match &stmt {
            Statement::Update(update) => update
                .restore_with_where(&mut ctx, Some(condition))
                .unwrap(),
            Statement::Delete(delete) => delete
                .restore_with_where(&mut ctx, Some(condition))
                .unwrap(),
            Statement::Insert(insert) => insert
                .restore_with_select_where(&mut ctx, condition)
                .unwrap(),
            other => panic!("unexpected statement: {other:?}"),
        }
        ctx.into_string()
    }

    #[test]
    fn dml_split_condition_replaces_where_without_marker_column() {
        let condition = "`id` >= 1 AND `id` <= 10";

        let update = restored("update t set a = 1 where a > 0", condition);
        assert_eq!(
            update,
            "UPDATE `test`.`t` SET `a`=1 WHERE `id` >= 1 AND `id` <= 10"
        );
        assert!(!update.contains("__sealdb_batch_where"));

        let delete = restored("delete from t where a > 0", condition);
        assert_eq!(
            delete,
            "DELETE FROM `test`.`t` WHERE `id` >= 1 AND `id` <= 10"
        );
        assert!(!delete.contains("__sealdb_batch_where"));

        let insert = restored("insert into t select a from s where a > 0", condition);
        assert_eq!(
            insert,
            "INSERT INTO `test`.`t` SELECT `a` AS `a` FROM `test`.`s` WHERE `id` >= 1 AND `id` <= 10"
        );
        assert!(!insert.contains("__sealdb_batch_where"));
    }

    #[test]
    fn dml_split_condition_keeps_real_marker_named_column() {
        let condition = "`id` >= 1 AND `id` <= 10";
        let update = restored(
            "update t set __sealdb_batch_where = 5 where a > 0",
            condition,
        );
        assert_eq!(
            update,
            "UPDATE `test`.`t` SET `__sealdb_batch_where`=5 WHERE `id` >= 1 AND `id` <= 10"
        );
    }
}
