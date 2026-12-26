//! ResultReorder (TiDB `pkg/planner/core/rule_result_reorder.go`).
//!
//! When `tidb_enable_ordered_result_mode` is on, TiDB injects (or completes) a
//! `Sort` on the first non-input-order operator of the plan so query results
//! are stable:
//!
//! * `Selection` / `Projection` / `Limit` / `TableDual` are input-order
//!   keepers — walk through them;
//! * an existing `Sort` gets every output column appended;
//! * otherwise a new `Sort` is injected above that operator.
//!
//! A single-column integer primary key (TiDB `pk_is_handle`) is a row handle,
//! and sorting by it alone is enough (`extractHandleCol`) when the first
//! non-input-order operator is a `DataSource`/`Selection`/`Limit` chain;
//! joins, aggregates, windows and set operations sort by every column of that
//! operator's pruned schema instead.
//!
//! SealDB's planner is AST-driven, so the rule rewrites the outer `SELECT`
//! statement instead of a logical plan. Synthesized items carry `reorder:
//! true`, which lets the planner render them as plan columns (`Column#N`) and
//! keep them from being folded away as user ORDER BY items.
use sealdb_infoschema::InfoSchema;
use sealdb_parser::ast::dml::{ByItem, SelectField, SelectStmt};
use sealdb_parser::ast::expressions::{ColumnNameExpr, ExprNode, ValueExpr, WindowFuncExpr};
use sealdb_types::Datum;

/// Append the output columns (or the row handle) to `select`'s result order.
pub fn reorder_result(select: &SelectStmt, is: &InfoSchema, current_db: &str) -> SelectStmt {
    let mut select = select.clone();
    let Some(keys) = sort_keys(&select, is, current_db) else {
        return select;
    };
    for key in keys {
        if select
            .order_by
            .iter()
            .any(|item| same_key(&item.expr, &key))
        {
            continue;
        }
        select.order_by.push(ByItem {
            expr: key,
            desc: false,
            reorder: true,
        });
    }
    select
}

fn sort_keys(select: &SelectStmt, is: &InfoSchema, current_db: &str) -> Option<Vec<ExprNode>> {
    if select.from.is_none() && select.from_item.is_none() && select.joins.is_empty() {
        return None;
    }
    // Window: `LogicalWindow` is not a handle chain, so ResultReorder sorts by
    // the pruned Window schema: function-argument columns, partition columns,
    // then the window result columns.
    if let Some(keys) = window_keys(select) {
        return Some(keys);
    }
    // Aggregation: `LogicalAggregation` is not a handle chain and its pruned
    // schema keeps the aggregate outputs referenced above (selected aggregate
    // fields; unselected GROUP BY columns are pruned from the schema).
    if select.group_by.is_empty() == false
        || select.fields.iter().any(|f| expr_has_aggregate(&f.expr))
        || select.having.as_ref().is_some_and(expr_has_aggregate)
    {
        return Some(select.fields.iter().map(|f| f.expr.clone()).collect());
    }
    let has_join = !select.joins.is_empty() || select.from_item.is_some();
    let has_subquery = select_has_subquery(select);
    if has_join || has_subquery {
        // `SELECT t1.* FROM t1 LEFT JOIN t2 …` joined on the left handle:
        // TiDB orders the result by the selected left columns only (the null
        // supplying side's join key is not part of the pruned output schema).
        if let Some(owner) = single_star_owner(select)
            && select.from_item.is_none()
            && select.selection.is_none()
            && let Some(from) = select.from.as_ref()
            && select.joins.len() == 1
            && select.joins[0].tp == sealdb_parser::ast::JoinType::LeftOuter
            && (from.name.eq_ignore_ascii_case(&owner)
                || from.resolve_name().eq_ignore_ascii_case(&owner))
        {
            let cols = table_columns(select, from, is, current_db);
            if !cols.is_empty() {
                return Some(
                    cols.into_iter()
                        .map(|name| column(&from.name, &name))
                        .collect(),
                );
            }
        }
        let keys = join_schema_columns(select, is, current_db);
        return (!keys.is_empty()).then_some(keys);
    }
    // Simple single-table query: the first non-input-order operator is the
    // DataSource (possibly under a Selection/Limit). Its pruned schema keeps
    // the columns referenced by the query block, and the integer row handle
    // alone orders it when that handle is in the schema.
    simple_table_keys(select, is, current_db)
}

fn expr_has_window(expr: &ExprNode) -> bool {
    match expr {
        ExprNode::Window(_) => true,
        ExprNode::Binary(b) => expr_has_window(&b.left) || expr_has_window(&b.right),
        ExprNode::Unary(u) => expr_has_window(&u.expr),
        ExprNode::Func(f) => f.args.iter().any(expr_has_window),
        ExprNode::Cast(c) => expr_has_window(&c.expr),
        ExprNode::Case(c) => {
            c.operand.as_deref().is_some_and(expr_has_window)
                || c.when_then
                    .iter()
                    .any(|(w, t)| expr_has_window(w) || expr_has_window(t))
                || c.else_expr.as_deref().is_some_and(expr_has_window)
        }
        _ => false,
    }
}

fn window_keys(select: &SelectStmt) -> Option<Vec<ExprNode>> {
    let mut window: Option<&WindowFuncExpr> = None;
    for field in &select.fields {
        if let Some(w) = find_window(&field.expr) {
            window = Some(w);
            break;
        }
    }
    let window = window?;
    let mut keys = Vec::new();
    for arg in &window.args {
        push_refs_as_columns(arg, &mut keys);
    }
    for part in &window.spec.partition_by {
        push_refs_as_columns(part, &mut keys);
    }
    for item in &window.spec.order_by {
        push_refs_as_columns(&item.expr, &mut keys);
    }
    for field in &select.fields {
        if !keys.iter().any(|k| same_key(k, &field.expr)) {
            keys.push(field.expr.clone());
        }
    }
    Some(keys)
}

fn find_window(expr: &ExprNode) -> Option<&WindowFuncExpr> {
    match expr {
        ExprNode::Window(w) => Some(w),
        ExprNode::Binary(b) => find_window(&b.left).or_else(|| find_window(&b.right)),
        ExprNode::Unary(u) => find_window(&u.expr),
        ExprNode::Func(f) => f.args.iter().find_map(find_window),
        ExprNode::Cast(c) => find_window(&c.expr),
        _ => None,
    }
}

fn push_refs_as_columns(expr: &ExprNode, out: &mut Vec<ExprNode>) {
    for (table, name) in expr.referenced_columns() {
        let col = ExprNode::Column(ColumnNameExpr {
            schema: None,
            table,
            name,
        });
        if !out.iter().any(|have| same_key(have, &col)) {
            out.push(col);
        }
    }
}

pub(crate) fn expr_has_aggregate(expr: &ExprNode) -> bool {
    match expr {
        ExprNode::Func(f) => is_aggregate_name(&f.name) || f.args.iter().any(expr_has_aggregate),
        ExprNode::Binary(b) => expr_has_aggregate(&b.left) || expr_has_aggregate(&b.right),
        ExprNode::Unary(u) => expr_has_aggregate(&u.expr),
        ExprNode::Cast(c) => expr_has_aggregate(&c.expr),
        ExprNode::Case(c) => {
            c.operand.as_deref().is_some_and(expr_has_aggregate)
                || c.when_then
                    .iter()
                    .any(|(w, t)| expr_has_aggregate(w) || expr_has_aggregate(t))
                || c.else_expr.as_deref().is_some_and(expr_has_aggregate)
        }
        ExprNode::Window(w) => w.args.iter().any(expr_has_aggregate),
        _ => false,
    }
}

fn is_aggregate_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "count"
            | "sum"
            | "avg"
            | "min"
            | "max"
            | "group_concat"
            | "bit_and"
            | "bit_or"
            | "bit_xor"
            | "std"
            | "stddev"
            | "stddev_pop"
            | "stddev_samp"
            | "var_pop"
            | "var_samp"
            | "variance"
            | "json_arrayagg"
            | "json_objectagg"
            | "any_value"
    )
}

fn select_has_subquery(select: &SelectStmt) -> bool {
    select.fields.iter().any(|f| f.expr.has_subquery())
        || select.selection.iter().any(|e| e.has_subquery())
        || select.having.iter().any(|e| e.has_subquery())
        || select.group_by.iter().any(|e| e.has_subquery())
        || select.order_by.iter().any(|b| b.expr.has_subquery())
}

fn simple_table_keys(
    select: &SelectStmt,
    is: &InfoSchema,
    current_db: &str,
) -> Option<Vec<ExprNode>> {
    let table = select.from.as_ref()?;
    let (db, name) = table.qualified(current_db);
    let info = is.table_by_name(&db, &name)?;
    let alias = table.name.clone();
    let stars = select
        .fields
        .iter()
        .any(|f| star_matches(&f.expr, Some(&alias)));
    if stars {
        // All visible columns, in table order; the handle optimization below
        // still narrows it to the primary key when one exists.
        let cols: Vec<ExprNode> = info
            .columns
            .iter()
            .filter(|c| !c.hidden)
            .map(|c| column(&alias, &c.name.o().to_string()))
            .collect();
        if let Some(handle) = handle_name(info) {
            if cols.iter().any(|c| same_column_name(c, &handle)) {
                return Some(vec![column(&alias, &handle)]);
            }
        }
        return Some(cols);
    }
    let mut referenced = Vec::new();
    for (_, name) in collect_query_refs(select) {
        if !referenced
            .iter()
            .any(|have: &String| have.eq_ignore_ascii_case(&name))
        {
            referenced.push(name);
        }
    }
    // DataSource schema keeps table column order.
    let mut cols: Vec<ExprNode> = info
        .columns
        .iter()
        .filter(|c| !c.hidden)
        .filter(|c| {
            referenced
                .iter()
                .any(|r| r.eq_ignore_ascii_case(c.name.o()))
        })
        .map(|c| column(&alias, &c.name.o().to_string()))
        .collect();
    if cols.is_empty() {
        // `SELECT 1 FROM t` forces a key column into the DataSource schema.
        if let Some(handle) = handle_name(info) {
            cols.push(column(&alias, &handle));
        } else if let Some(first) = info.columns.iter().find(|c| !c.hidden) {
            cols.push(column(&alias, &first.name.o().to_string()));
        }
        return Some(cols);
    }
    if let Some(handle) = handle_name(info)
        && cols.iter().any(|c| same_column_name(c, &handle))
    {
        return Some(vec![column(&alias, &handle)]);
    }
    Some(cols)
}

fn handle_name(info: &sealdb_meta::model::table::TableInfo) -> Option<String> {
    if !info.pk_is_handle {
        return None;
    }
    let primary = info.indices.iter().find(|index| index.primary)?;
    primary.columns.first().map(|c| c.name.o().to_string())
}

fn collect_query_refs(select: &SelectStmt) -> Vec<(Option<String>, String)> {
    let mut out = Vec::new();
    for field in &select.fields {
        if !is_star_expr(&field.expr) {
            out.extend(field.expr.referenced_columns());
        }
    }
    if let Some(sel) = &select.selection {
        out.extend(sel.referenced_columns());
    }
    for join in &select.joins {
        out.extend(join.on.referenced_columns());
    }
    for expr in &select.group_by {
        out.extend(expr.referenced_columns());
    }
    if let Some(having) = &select.having {
        out.extend(having.referenced_columns());
    }
    for item in &select.order_by {
        out.extend(item.expr.referenced_columns());
    }
    out
}

fn join_schema_columns(select: &SelectStmt, is: &InfoSchema, current_db: &str) -> Vec<ExprNode> {
    let mut refs = collect_query_refs(select);
    // Unqualified columns cannot be attributed reliably without full name
    // resolution; keep them out of the per-table schema walk.
    refs.retain(|(table, _)| table.is_some());
    let mut out = Vec::new();
    for table in select.join_tables() {
        let alias = table.name.clone();
        let has_star = select
            .fields
            .iter()
            .any(|f| star_matches(&f.expr, Some(&alias)));
        let cols = table_columns(select, table, is, current_db);
        if cols.is_empty() {
            // Derived table: expose the CTE/seed field names.
            let derived_cols = derived_columns(select, &alias);
            for name in derived_cols {
                if has_star
                    || refs.iter().any(|(t, n)| {
                        t.as_deref().is_some_and(|q| {
                            qualifies(
                                Some(&q.to_string()),
                                &table.name,
                                table.resolve_name(),
                                &alias,
                            )
                        }) && n.eq_ignore_ascii_case(&name)
                    })
                {
                    out.push(column(&alias, &name));
                }
            }
            continue;
        }
        for col in cols {
            let needed = has_star
                || refs.iter().any(|(t, n)| {
                    n.eq_ignore_ascii_case(&col)
                        && t.as_deref().is_some_and(|q| {
                            qualifies(
                                Some(&q.to_string()),
                                &table.name,
                                table.resolve_name(),
                                &alias,
                            )
                        })
                });
            if needed {
                out.push(column(&alias, &col));
            }
        }
    }
    out
}

fn qualifies(table: Option<&String>, name: &str, physical: &str, alias: &str) -> bool {
    let Some(t) = table else { return false };
    t.eq_ignore_ascii_case(name)
        || t.eq_ignore_ascii_case(physical)
        || t.eq_ignore_ascii_case(alias)
}

fn table_columns(
    _select: &SelectStmt,
    table: &sealdb_parser::ast::ddl::TableName,
    is: &InfoSchema,
    current_db: &str,
) -> Vec<String> {
    let (db, name) = table.qualified(current_db);
    let Some(info) = is.table_by_name(&db, &name) else {
        return Vec::new();
    };
    info.columns
        .iter()
        .filter(|c| !c.hidden)
        .map(|c| c.name.o().to_string())
        .collect()
}

fn derived_columns(select: &SelectStmt, alias: &str) -> Vec<String> {
    if let Some(with) = select.with.as_ref()
        && let Some(cte) = with.find(alias)
    {
        return cte
            .query
            .fields
            .iter()
            .filter_map(|f| {
                f.as_name.clone().or_else(|| match &f.expr {
                    ExprNode::Column(c) => Some(c.name.clone()),
                    _ => None,
                })
            })
            .collect();
    }
    Vec::new()
}

fn column(table: &str, name: &str) -> ExprNode {
    ExprNode::Column(ColumnNameExpr {
        schema: None,
        table: Some(table.to_string()),
        name: name.to_string(),
    })
}

fn is_star_expr(expr: &ExprNode) -> bool {
    match expr {
        ExprNode::Column(c) => c.name == "*",
        ExprNode::Value(v) => {
            matches!(&v.datum, Datum::Bytes(b) if b == b"*" || b.ends_with(b".*"))
        }
        _ => false,
    }
}

/// Table owner of a single `t.*` SELECT list item.
fn single_star_owner(select: &SelectStmt) -> Option<String> {
    let [field] = select.fields.as_slice() else {
        return None;
    };
    match &field.expr {
        ExprNode::Column(col) if col.name == "*" => col.table.clone(),
        ExprNode::Value(ValueExpr {
            datum: Datum::Bytes(b),
        }) => {
            let text = String::from_utf8_lossy(b);
            text.strip_suffix(".*").map(|owner| owner.to_string())
        }
        _ => None,
    }
}

fn star_matches(expr: &ExprNode, table: Option<&str>) -> bool {
    match expr {
        ExprNode::Column(c) if c.name == "*" => match (table, c.table.as_deref()) {
            (Some(t), Some(owner)) => t.eq_ignore_ascii_case(owner),
            _ => true,
        },
        ExprNode::Value(v) => match &v.datum {
            Datum::Bytes(b) if b == b"*" => true,
            Datum::Bytes(b) if b.ends_with(b".*") => {
                let owner = String::from_utf8_lossy(&b[..b.len() - 2]);
                match table {
                    Some(t) => t.eq_ignore_ascii_case(&owner),
                    None => true,
                }
            }
            _ => false,
        },
        _ => false,
    }
}

fn same_column_name(expr: &ExprNode, name: &str) -> bool {
    matches!(expr, ExprNode::Column(c) if c.name.eq_ignore_ascii_case(name))
}

/// Two sort keys name the same output column when their names match and their
/// qualifiers are compatible (`a` ≡ `t.a`); other expressions compare by text.
pub(crate) fn same_key(left: &ExprNode, right: &ExprNode) -> bool {
    match (left, right) {
        (ExprNode::Column(l), ExprNode::Column(r)) => {
            l.name.eq_ignore_ascii_case(&r.name)
                && match (&l.table, &r.table) {
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                    _ => true,
                }
        }
        _ => left.restore_string() == right.restore_string(),
    }
}

#[allow(dead_code)]
fn is_star_select(select: &SelectStmt) -> bool {
    matches!(
        select.fields.as_slice(),
        [SelectField { expr: ExprNode::Value(ValueExpr { datum: Datum::Bytes(bytes) }), .. }]
            if bytes == b"*"
    )
}
