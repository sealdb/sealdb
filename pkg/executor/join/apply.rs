// core path: NestedLoopApplyExec for EXISTS / IN / scalar / ANY/ALL, and
// LateralApplyExec for `FROM t, LATERAL (SELECT …)`. Both stream outer rows
// chunk by chunk: `next()` filters/projects one outer chunk at a time instead
// of materializing the whole outer side in `open()`.
// Optional parallel apply: `SEALDB_APPLY_CONCURRENCY` workers (default 1,
// row order preserved). Subquery bodies are ResultSetNode so
// UNION/EXCEPT/INTERSECT run through UnionExec.
// Completeness wave / not this feature: parallel apply worker pool wired to
// `tidb_executor_concurrency`; subquery JOIN; derived tables flatten to CTEs.
// Subquery statements are planned and executed through the `SubqueryRunner`
// injected by `ExecutorBuilder`, so this module does not call the planner.
// SELECT-list scalar subqueries reuse SubqueryEvalCtx.
use crate::internal::exec::{Executor, QueryResult};
use sealdb_domain::Domain;
use sealdb_errno::{ERR_SUBQUERY_NO_1_ROW, ERR_UNKNOWN_ERROR, ERR_VIEW_WRONG_LIST, Error, Result};
use sealdb_expression::{
    CollateMode, collation_mode, compare_under, eval_expr_with_row, eval_filter, truthy,
    with_collation,
};
use sealdb_kv::TxnHandle;
use sealdb_parser::ast::expressions::{
    BetweenExpr, BinaryOpExpr, CaseExpr, ColumnNameExpr, ExistsExpr, ExprNode, FuncCallExpr,
    FuncCastExpr, InListExpr, InSubqueryExpr, IsNullExpr, PatternLikeExpr, QuantifiedCmpExpr,
    RowExpr, ScalarSubqueryExpr, UnaryOpExpr, ValueExpr,
};
use sealdb_parser::ast::{
    CommonTableExpression, ResultSetNode, SelectField, SelectStmt, SetOprStmt, Statement,
    WithClause,
};
use sealdb_parser::opcode::Op;
use sealdb_types::Datum;
use sealdb_util::chunk::Chunk;
use std::collections::HashMap;
use std::sync::Arc;
use std::thread;

/// Plans and executes a rewritten subquery `Statement` against the active
/// transaction. `ExecutorBuilder` injects this into Apply executors so the
/// join module never reaches into `sealdb_planner` directly.
pub(crate) type SubqueryRunner = Arc<
    dyn Fn(&Statement, &Arc<Domain>, &str, &Arc<TxnHandle>) -> Result<QueryResult> + Send + Sync,
>;

pub struct NestedLoopApplyExec {
    filter: ExprNode,
    child: Box<dyn Executor>,
    domain: Arc<Domain>,
    current_db: String,
    txn: Arc<TxnHandle>,
    outer_table: Option<String>,
    /// Outer SELECT WITH — EXISTS/IN bodies that reference those CTEs need it.
    outer_with: Option<WithClause>,
    runner: SubqueryRunner,
    schema: Vec<String>,
}

impl NestedLoopApplyExec {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        filter: ExprNode,
        child: Box<dyn Executor>,
        domain: Arc<Domain>,
        current_db: impl Into<String>,
        txn: Arc<TxnHandle>,
        outer_table: Option<String>,
        outer_with: Option<WithClause>,
        runner: SubqueryRunner,
    ) -> Self {
        Self {
            filter,
            child,
            domain,
            current_db: current_db.into(),
            txn,
            outer_table,
            outer_with,
            runner,
            schema: Vec::new(),
        }
    }
}

impl Executor for NestedLoopApplyExec {
    fn open(&mut self) -> Result<()> {
        self.child.open()?;
        self.schema = self.child.schema().to_vec();
        Ok(())
    }

    fn next(&mut self) -> Result<Option<Chunk>> {
        loop {
            let Some(input) = self.child.next()? else {
                return Ok(None);
            };
            let mut outer = Vec::with_capacity(input.num_rows());
            for i in 0..input.num_rows() {
                outer.push(input.get_row(i));
            }
            let kept = filter_outer_rows(
                outer,
                &self.filter,
                &self.schema,
                &self.domain,
                &self.current_db,
                &self.txn,
                &self.outer_table,
                self.outer_with.as_ref(),
                &self.runner,
            )?;
            if kept.is_empty() {
                continue;
            }
            let mut chunk = Chunk::new(self.schema.len(), kept.len());
            for row in kept {
                chunk.append_row(row);
            }
            return Ok(Some(chunk));
        }
    }

    fn close(&mut self) -> Result<()> {
        self.child.close()
    }

    fn schema(&self) -> &[String] {
        &self.schema
    }
}

/// Lateral derived table execution (`FROM t1, LATERAL (SELECT …) lat`).
///
/// The outer Build child feeds each row to the correlated lateral subquery;
/// references to outer columns are bound to literals before the inner query is
/// planned/executed, and every inner row is appended to its outer row (inner
/// join semantics).
pub struct LateralApplyExec {
    child: Box<dyn Executor>,
    inner_select: SelectStmt,
    alias: String,
    cte_columns: Vec<String>,
    outer_projection: Option<Vec<String>>,
    outer_aliases: Vec<String>,
    domain: Arc<Domain>,
    current_db: String,
    txn: Arc<TxnHandle>,
    runner: SubqueryRunner,
    schema: Vec<String>,
    /// Outer output schema (before the lateral inner columns are appended).
    outer_schema: Vec<String>,
    /// Projection indices from `outer_raw_schema` to the outer row schema.
    outer_indices: Option<Vec<usize>>,
    /// Shared subquery result cache across lateral rows.
    cache: HashMap<String, QueryResult>,
}

impl LateralApplyExec {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        child: Box<dyn Executor>,
        inner_select: SelectStmt,
        alias: String,
        cte_columns: Vec<String>,
        outer_projection: Option<Vec<String>>,
        outer_aliases: Vec<String>,
        domain: Arc<Domain>,
        current_db: impl Into<String>,
        txn: Arc<TxnHandle>,
        runner: SubqueryRunner,
    ) -> Self {
        Self {
            child,
            inner_select,
            alias,
            cte_columns,
            outer_projection,
            outer_aliases,
            domain,
            current_db: current_db.into(),
            txn,
            runner,
            schema: Vec::new(),
            outer_schema: Vec::new(),
            outer_indices: None,
            cache: HashMap::new(),
        }
    }
}

fn strip_hidden_schema(name: &str) -> &str {
    name.strip_prefix('\u{1}').unwrap_or(name)
}

fn table_col_suffix(name: &str) -> String {
    let clean = name.replace('`', "");
    let parts: Vec<&str> = clean.split('.').collect();
    if parts.len() >= 2 {
        format!("{}.{}", parts[parts.len() - 2], parts[parts.len() - 1])
    } else {
        clean
    }
}

impl Executor for LateralApplyExec {
    fn open(&mut self) -> Result<()> {
        self.child.open()?;
        let raw_schema: Vec<String> = self.child.schema().to_vec();
        let outer_schema = if let Some(proj) = &self.outer_projection {
            let mut indices = Vec::with_capacity(proj.len());
            for want in proj {
                let want_suffix = table_col_suffix(want);
                let idx = raw_schema
                    .iter()
                    .position(|have| {
                        let have = strip_hidden_schema(have);
                        have.eq_ignore_ascii_case(want)
                            || table_col_suffix(have).eq_ignore_ascii_case(&want_suffix)
                    })
                    .ok_or_else(|| {
                        Error::new(
                            ERR_UNKNOWN_ERROR,
                            format!("lateral outer projection missing column {want}"),
                        )
                    })?;
                indices.push(idx);
            }
            self.outer_indices = Some(indices);
            proj.clone()
        } else {
            self.outer_indices = None;
            raw_schema
                .iter()
                .map(|raw| {
                    let clean = strip_hidden_schema(raw);
                    if clean.contains('.') {
                        clean.to_string()
                    } else if self.outer_aliases.len() == 1 {
                        format!("{}.{}", self.outer_aliases[0], clean)
                    } else {
                        clean.to_string()
                    }
                })
                .collect()
        };
        let inner_names: Vec<String> = if !self.cte_columns.is_empty() {
            self.cte_columns.clone()
        } else {
            cte_output_names_for_select(&self.inner_select)
        };
        let mut inner_names = inner_names
            .into_iter()
            .map(|c| {
                if c.contains('.') {
                    c
                } else {
                    format!("{}.{}", self.alias, c)
                }
            })
            .collect::<Vec<_>>();
        self.outer_schema = outer_schema.clone();
        self.schema = outer_schema;
        self.schema.append(&mut inner_names);
        self.cache.clear();
        Ok(())
    }

    fn next(&mut self) -> Result<Option<Chunk>> {
        loop {
            let Some(input) = self.child.next()? else {
                return Ok(None);
            };
            let mut raw_rows = Vec::with_capacity(input.num_rows());
            for i in 0..input.num_rows() {
                raw_rows.push(input.get_row(i));
            }
            let outer_schema = self.outer_schema.clone();
            let outer_rows = match &self.outer_indices {
                Some(indices) => raw_rows
                    .into_iter()
                    .map(|row| {
                        indices
                            .iter()
                            .map(|&i| row.get(i).cloned().unwrap_or(Datum::Null))
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>(),
                None => raw_rows,
            };
            let mut out = Vec::new();
            for outer_row in outer_rows {
                let ctx = ApplyCtx {
                    domain: Arc::clone(&self.domain),
                    current_db: self.current_db.clone(),
                    txn: Arc::clone(&self.txn),
                    outer_table: self.outer_aliases.first().cloned(),
                    outer_with: None,
                    runner: Arc::clone(&self.runner),
                    outer_schema: outer_schema.clone(),
                    outer_row: outer_row.clone(),
                    enclosing_tables: Vec::new(),
                    enclosing_cols: Vec::new(),
                };
                let bound =
                    bind_select_with_cte_schemas(&self.inner_select, &ctx, &HashMap::new())?;
                let result = run_result_set(&ResultSetNode::Select(bound), &ctx, &mut self.cache)?;
                if !self.cte_columns.is_empty() && result.columns.len() != self.cte_columns.len() {
                    return Err(Error::new(
                        ERR_VIEW_WRONG_LIST,
                        "In definition of view, derived table or common table expression, SELECT list and column names list have different column counts",
                    ));
                }
                for inner_row in result.rows.into_iter() {
                    let mut row = outer_row.clone();
                    row.extend(inner_row);
                    out.push(row);
                }
            }
            if out.is_empty() {
                continue;
            }
            let mut chunk = Chunk::new(self.schema.len(), out.len());
            for row in out {
                chunk.append_row(row);
            }
            return Ok(Some(chunk));
        }
    }

    fn close(&mut self) -> Result<()> {
        self.child.close()
    }

    fn schema(&self) -> &[String] {
        &self.schema
    }
}

fn cte_output_names_for_select(select: &SelectStmt) -> Vec<String> {
    let mut names = Vec::new();
    for field in &select.fields {
        if let Some(name) = &field.as_name
            && !name.is_empty()
        {
            names.push(name.clone());
        } else if let ExprNode::Column(c) = &field.expr {
            names.push(c.name.clone());
        } else if let ExprNode::Value(v) = &field.expr
            && v.datum == Datum::Bytes(b"*".to_vec())
        {
            // `SELECT *` lateral: fall back to the inner table's columns.
            if let Some(from) = &select.from {
                names.push(format!("{}.*", from.resolve_name()));
            }
        } else {
            names.push(String::new());
        }
    }
    names
}

/// Worker count for NestedLoopApply. Default 1 (serial); set
/// `SEALDB_APPLY_CONCURRENCY` to fan out outer rows across threads.
fn apply_concurrency() -> usize {
    std::env::var("SEALDB_APPLY_CONCURRENCY")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|n: &usize| *n > 0)
        .unwrap_or(1)
}

#[allow(clippy::too_many_arguments)]
fn filter_outer_rows(
    rows: Vec<Vec<Datum>>,
    filter: &ExprNode,
    schema: &[String],
    domain: &Arc<Domain>,
    current_db: &str,
    txn: &Arc<TxnHandle>,
    outer_table: &Option<String>,
    outer_with: Option<&WithClause>,
    runner: &SubqueryRunner,
) -> Result<Vec<Vec<Datum>>> {
    let workers = apply_concurrency().min(rows.len().max(1));
    if workers <= 1 {
        return filter_outer_rows_serial(
            rows,
            filter,
            schema,
            domain,
            current_db,
            txn,
            outer_table,
            outer_with,
            runner,
        );
    }
    let chunk_len = rows.len().div_ceil(workers);
    let mut parts = Vec::new();
    let mut rest = rows;
    while !rest.is_empty() {
        let take = chunk_len.min(rest.len());
        parts.push(rest.drain(..take).collect::<Vec<_>>());
    }
    let mode = collation_mode();
    let mut handles = Vec::with_capacity(parts.len());
    for part in parts {
        let filter = filter.clone();
        let schema = schema.to_vec();
        let domain = Arc::clone(domain);
        let current_db = current_db.to_string();
        let txn = Arc::clone(txn);
        let outer_table = outer_table.clone();
        let outer_with = outer_with.cloned();
        let runner = Arc::clone(runner);
        handles.push(thread::spawn(move || {
            with_collation(mode, || {
                filter_outer_rows_serial(
                    part,
                    &filter,
                    &schema,
                    &domain,
                    &current_db,
                    &txn,
                    &outer_table,
                    outer_with.as_ref(),
                    &runner,
                )
            })
        }));
    }
    let mut out = Vec::new();
    for handle in handles {
        out.extend(
            handle
                .join()
                .map_err(|_| Error::new(ERR_UNKNOWN_ERROR, "parallel apply worker panicked"))??,
        );
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn filter_outer_rows_serial(
    rows: Vec<Vec<Datum>>,
    filter: &ExprNode,
    schema: &[String],
    domain: &Arc<Domain>,
    current_db: &str,
    txn: &Arc<TxnHandle>,
    outer_table: &Option<String>,
    outer_with: Option<&WithClause>,
    runner: &SubqueryRunner,
) -> Result<Vec<Vec<Datum>>> {
    let mut cache = HashMap::new();
    let mut kept = Vec::new();
    for row in rows {
        let ctx = ApplyCtx {
            domain: Arc::clone(domain),
            current_db: current_db.to_string(),
            txn: Arc::clone(txn),
            outer_table: outer_table.clone(),
            outer_with: outer_with.cloned(),
            runner: Arc::clone(runner),
            outer_schema: schema.to_vec(),
            outer_row: row.clone(),
            enclosing_tables: Vec::new(),
            enclosing_cols: Vec::new(),
        };
        let rewritten = materialize(filter, &ctx, &mut cache)?;
        if eval_filter(&rewritten, schema, &row)? {
            kept.push(row);
        }
    }
    Ok(kept)
}

struct ApplyCtx {
    domain: Arc<Domain>,
    current_db: String,
    txn: Arc<TxnHandle>,
    outer_table: Option<String>,
    outer_with: Option<WithClause>,
    runner: SubqueryRunner,
    outer_schema: Vec<String>,
    outer_row: Vec<Datum>,
    /// Columns of scopes between `outer_row` and the query being bound. A
    /// reference that names one of them stays a column (the executor's Apply
    /// resolves it against the enclosing row) instead of taking the outer
    /// value, so nested subqueries keep inner-scope columns inner.
    enclosing_tables: Vec<String>,
    enclosing_cols: Vec<String>,
}

/// Runs nested subqueries while projecting a row (SELECT-list scalar subquery).
pub(crate) struct SubqueryEvalCtx {
    domain: Arc<Domain>,
    current_db: String,
    txn: Arc<TxnHandle>,
    outer_table: Option<String>,
    runner: SubqueryRunner,
    cache: HashMap<String, QueryResult>,
}

impl SubqueryEvalCtx {
    pub(crate) fn new(
        domain: Arc<Domain>,
        current_db: impl Into<String>,
        txn: Arc<TxnHandle>,
        outer_table: Option<String>,
        runner: SubqueryRunner,
    ) -> Self {
        Self {
            domain,
            current_db: current_db.into(),
            txn,
            outer_table,
            runner,
            cache: HashMap::new(),
        }
    }

    /// Materialize subqueries in `expr` against `row`, then evaluate.
    pub(crate) fn eval(
        &mut self,
        expr: &ExprNode,
        schema: &[String],
        row: &[Datum],
    ) -> Result<Datum> {
        if !expr.has_subquery() {
            return eval_expr_with_row(expr, schema, row);
        }
        let ctx = ApplyCtx {
            domain: Arc::clone(&self.domain),
            current_db: self.current_db.clone(),
            txn: Arc::clone(&self.txn),
            outer_table: self.outer_table.clone(),
            outer_with: None,
            runner: Arc::clone(&self.runner),
            outer_schema: schema.to_vec(),
            outer_row: row.to_vec(),
            enclosing_tables: Vec::new(),
            enclosing_cols: Vec::new(),
        };
        let rewritten = materialize(expr, &ctx, &mut self.cache)?;
        eval_expr_with_row(&rewritten, schema, row)
    }

    /// True when `expr` contains a subquery that qualifies a column with this
    /// context's outer table (i.e. it is correlated to the enclosing row).
    pub(crate) fn references_outer(&self, expr: &ExprNode) -> bool {
        let Some(outer) = self.outer_table.as_deref() else {
            return false;
        };
        let mut columns = Vec::new();
        expr.collect_columns(&mut columns);
        columns.iter().any(|(table, _)| {
            table
                .as_deref()
                .is_some_and(|table| table.eq_ignore_ascii_case(outer))
        })
    }

    /// Like `eval`, but subqueries do not see the target row as an outer scope.
    /// TiDB does not expose INSERT target columns to a nested scalar subquery
    /// (`INSERT INTO t VALUES ((SELECT not b))` is 1054), while bare expressions
    /// still evaluate against the target row.
    pub(crate) fn eval_without_outer_row(
        &mut self,
        expr: &ExprNode,
        schema: &[String],
        row: &[Datum],
    ) -> Result<Datum> {
        if !expr.has_subquery() {
            return eval_expr_with_row(expr, schema, row);
        }
        let ctx = ApplyCtx {
            domain: Arc::clone(&self.domain),
            current_db: self.current_db.clone(),
            txn: Arc::clone(&self.txn),
            outer_table: self.outer_table.clone(),
            outer_with: None,
            runner: Arc::clone(&self.runner),
            outer_schema: Vec::new(),
            outer_row: Vec::new(),
            enclosing_tables: Vec::new(),
            enclosing_cols: Vec::new(),
        };
        let rewritten = materialize(expr, &ctx, &mut self.cache)?;
        eval_expr_with_row(&rewritten, schema, row)
    }
}

fn materialize(
    expr: &ExprNode,
    ctx: &ApplyCtx,
    cache: &mut HashMap<String, QueryResult>,
) -> Result<ExprNode> {
    match expr {
        ExprNode::Exists(exists) => Ok(ExprNode::Value(ValueExpr {
            datum: eval_exists(exists, ctx, cache)?,
        })),
        ExprNode::InSubquery(sub) => Ok(ExprNode::Value(ValueExpr {
            datum: eval_in_subquery(sub, ctx, cache)?,
        })),
        ExprNode::ScalarSubquery(sub) => Ok(ExprNode::Value(ValueExpr {
            datum: eval_scalar_subquery(sub, ctx, cache)?,
        })),
        ExprNode::QuantifiedCmp(cmp) => Ok(ExprNode::Value(ValueExpr {
            datum: eval_quantified_cmp(cmp, ctx, cache)?,
        })),
        ExprNode::Binary(bin) => {
            // A row comparison against a scalar subquery compares the full
            // subquery row: `(a, b) = (SELECT x, y …)` / `ROW(1, 1) > (SELECT …)`.
            let row_compare = matches!(bin.left.as_ref(), ExprNode::Row(_))
                || matches!(bin.right.as_ref(), ExprNode::Row(_));
            let materialize_operand = |expr: &ExprNode,
                                       ctx: &ApplyCtx,
                                       cache: &mut HashMap<String, QueryResult>|
             -> Result<ExprNode> {
                if row_compare && matches!(expr, ExprNode::ScalarSubquery(_)) {
                    let values = eval_row_operand(expr, ctx, cache)?;
                    return Ok(ExprNode::Row(RowExpr {
                        exprs: values
                            .into_iter()
                            .map(|datum| ExprNode::Value(ValueExpr { datum }))
                            .collect(),
                    }));
                }
                materialize(expr, ctx, cache)
            };
            Ok(ExprNode::Binary(BinaryOpExpr {
                op: bin.op,
                left: Box::new(materialize_operand(&bin.left, ctx, cache)?),
                right: Box::new(materialize_operand(&bin.right, ctx, cache)?),
                single_cnf_item: false,
            }))
        }
        ExprNode::Unary(unary) => Ok(ExprNode::Unary(UnaryOpExpr {
            op: unary.op,
            expr: Box::new(materialize(&unary.expr, ctx, cache)?),
        })),
        ExprNode::Func(func) => Ok(ExprNode::Func(FuncCallExpr {
            name: func.name.clone(),
            args: func
                .args
                .iter()
                .map(|arg| materialize(arg, ctx, cache))
                .collect::<Result<Vec<_>>>()?,
            distinct: func.distinct,
            order_by: Vec::new(),
            separator: None,
        })),
        ExprNode::Cast(cast) => Ok(ExprNode::Cast(FuncCastExpr {
            expr: Box::new(materialize(&cast.expr, ctx, cache)?),
            target: cast.target.clone(),
            json: cast.json,
        })),
        ExprNode::InList(list) => Ok(ExprNode::InList(InListExpr {
            expr: Box::new(materialize(&list.expr, ctx, cache)?),
            not: list.not,
            list: list
                .list
                .iter()
                .map(|item| materialize(item, ctx, cache))
                .collect::<Result<Vec<_>>>()?,
        })),
        ExprNode::Between(between) => Ok(ExprNode::Between(BetweenExpr {
            expr: Box::new(materialize(&between.expr, ctx, cache)?),
            not: between.not,
            low: Box::new(materialize(&between.low, ctx, cache)?),
            high: Box::new(materialize(&between.high, ctx, cache)?),
        })),
        ExprNode::Like(like) => Ok(ExprNode::Like(PatternLikeExpr {
            expr: Box::new(materialize(&like.expr, ctx, cache)?),
            not: like.not,
            pattern: Box::new(materialize(&like.pattern, ctx, cache)?),
            ci: like.ci,
        })),
        ExprNode::IsNull(is_null) => Ok(ExprNode::IsNull(IsNullExpr {
            expr: Box::new(materialize(&is_null.expr, ctx, cache)?),
            not: is_null.not,
        })),
        // CASE is lazy in TiDB: only the branch that is taken runs, so an
        // untaken branch's subquery must not be materialized (it may even be
        // an erroring multi-row scalar). The caller evaluates the result against
        // exactly `ctx.outer_schema`/`ctx.outer_row`, so conditions can be
        // decided here.
        ExprNode::Case(case) => {
            let taken = match &case.operand {
                Some(operand) => {
                    let operand = materialize(operand, ctx, cache)?;
                    let operand = eval_expr_with_row(&operand, &ctx.outer_schema, &ctx.outer_row)?;
                    let mut taken = None;
                    for (when, then) in &case.when_then {
                        let when = materialize(when, ctx, cache)?;
                        let when = eval_expr_with_row(&when, &ctx.outer_schema, &ctx.outer_row)?;
                        let matched =
                            !operand.is_null() && !when.is_null() && operand.compare(&when).is_eq();
                        if matched {
                            taken = Some(then);
                            break;
                        }
                    }
                    taken
                }
                None => {
                    let mut taken = None;
                    for (when, then) in &case.when_then {
                        let when = materialize(when, ctx, cache)?;
                        let cond = eval_expr_with_row(&when, &ctx.outer_schema, &ctx.outer_row)?;
                        if truthy(&cond).unwrap_or(false) {
                            taken = Some(then);
                            break;
                        }
                    }
                    taken
                }
            };
            match taken.or(case.else_expr.as_deref()) {
                Some(branch) => materialize(branch, ctx, cache),
                None => Ok(ExprNode::Value(ValueExpr { datum: Datum::Null })),
            }
        }
        other => Ok(other.clone()),
    }
}

fn eval_exists(
    exists: &ExistsExpr,
    ctx: &ApplyCtx,
    cache: &mut HashMap<String, QueryResult>,
) -> Result<Datum> {
    let mut inner = bind_result_set(&exists.query, ctx)?;
    inner.cap_limit(1);
    let result = run_result_set(&inner, ctx, cache)?;
    Ok(bool_datum(result.rows.is_empty() == exists.not))
}

/// Evaluate the left operand of `IN (subquery)` / quantified comparison: a
/// row constructor yields its element values and a scalar subquery yields its
/// single row as a tuple (`(SELECT a, b FROM …) = ANY (SELECT x, y FROM …)`).
fn eval_row_operand(
    expr: &ExprNode,
    ctx: &ApplyCtx,
    cache: &mut HashMap<String, QueryResult>,
) -> Result<Vec<Datum>> {
    match expr {
        ExprNode::ScalarSubquery(sub) => {
            let inner = bind_result_set(&sub.query, ctx)?;
            let result = run_result_set(&inner, ctx, cache)?;
            if result.rows.len() > 1 {
                return Err(Error::new(
                    ERR_SUBQUERY_NO_1_ROW,
                    "Subquery returns more than 1 row",
                ));
            }
            match result.rows.first() {
                Some(row) if !row.is_empty() => Ok(row.clone()),
                _ => Ok(vec![Datum::Null]),
            }
        }
        ExprNode::Row(row) => {
            let mut values = Vec::with_capacity(row.exprs.len());
            for item in &row.exprs {
                let item = materialize(item, ctx, cache)?;
                values.push(eval_expr_with_row(
                    &item,
                    &ctx.outer_schema,
                    &ctx.outer_row,
                )?);
            }
            Ok(values)
        }
        other => {
            let left = materialize(other, ctx, cache)?;
            Ok(vec![eval_expr_with_row(
                &left,
                &ctx.outer_schema,
                &ctx.outer_row,
            )?])
        }
    }
}

fn eval_in_subquery(
    sub: &InSubqueryExpr,
    ctx: &ApplyCtx,
    cache: &mut HashMap<String, QueryResult>,
) -> Result<Datum> {
    // Row constructors compare element-wise: `(a, b) IN (SELECT x, y …)`.
    let left_values = eval_row_operand(&sub.expr, ctx, cache)?;
    let inner = bind_result_set(&sub.query, ctx)?;
    let result = run_result_set(&inner, ctx, cache)?;
    let mode = subquery_output_collation(&sub.query);
    let mut saw_null = false;
    for row in &result.rows {
        // Three-valued key comparison, matching TiDB's null-aware anti join: a
        // NULL operand (on either side) only makes the row "possibly equal"
        // when every other key agrees; a definite mismatch rules the row out.
        let mut mismatch = false;
        let mut row_null = false;
        for (i, left) in left_values.iter().enumerate() {
            let value = row.get(i).cloned().unwrap_or(Datum::Null);
            if left.is_null() || value.is_null() {
                row_null = true;
                continue;
            }
            let ord = match mode {
                Some(mode) => compare_under(mode, left, &value)?,
                None => left.compare(&value),
            };
            if !ord.is_eq() {
                mismatch = true;
                break;
            }
        }
        if mismatch {
            continue;
        }
        if !row_null {
            return Ok(bool_datum(!sub.not));
        }
        saw_null = true;
    }
    if saw_null {
        Ok(Datum::Null)
    } else {
        Ok(bool_datum(sub.not))
    }
}

/// Evaluate `left op ANY|ALL (subquery)` with three-valued SQL logic.
/// Empty ANY is false; empty ALL is true. A NULL comparison yields NULL
/// unless another row already decided the quantifier.
fn eval_quantified_cmp(
    cmp: &QuantifiedCmpExpr,
    ctx: &ApplyCtx,
    cache: &mut HashMap<String, QueryResult>,
) -> Result<Datum> {
    let left_values = eval_row_operand(&cmp.expr, ctx, cache)?;
    let mode = subquery_output_collation(&cmp.query);
    let inner = bind_result_set(&cmp.query, ctx)?;
    let result = run_result_set(&inner, ctx, cache)?;
    if result.rows.is_empty() {
        return Ok(bool_datum(cmp.all));
    }
    if left_values.len() == 1 && left_values[0].is_null() {
        return Ok(Datum::Null);
    }
    let eval_row = |row: &[Datum]| -> Result<Option<bool>> {
        if left_values.len() == 1 {
            let value = row.first().cloned().unwrap_or(Datum::Null);
            if value.is_null() {
                return Ok(None);
            }
            return cmp_op(&left_values[0], cmp.op, &value, mode).map(Some);
        }
        let mut saw_null = false;
        for (i, left) in left_values.iter().enumerate() {
            let value = row.get(i).cloned().unwrap_or(Datum::Null);
            if left.is_null() || value.is_null() {
                saw_null = true;
                continue;
            }
            let matched = cmp_op(left, cmp.op, &value, mode)?;
            // Equality/inequality over a tuple is decided by the first
            // definite mismatch; ordering operators stay element-wise and are
            // not exercised for row subqueries here.
            match cmp.op {
                Op::Eq => {
                    if !matched {
                        return Ok(Some(false));
                    }
                }
                Op::Ne => {
                    if matched {
                        return Ok(Some(false));
                    }
                }
                _ => {
                    if !matched {
                        return Ok(Some(false));
                    }
                }
            }
        }
        if saw_null { Ok(None) } else { Ok(Some(true)) }
    };
    let mut saw_null = false;
    for row in &result.rows {
        let Some(matched) = eval_row(row)? else {
            saw_null = true;
            continue;
        };
        if cmp.all {
            if !matched {
                return Ok(bool_datum(false));
            }
        } else if matched {
            return Ok(bool_datum(true));
        }
    }
    if saw_null {
        Ok(Datum::Null)
    } else {
        Ok(bool_datum(cmp.all))
    }
}

fn cmp_op(left: &Datum, op: Op, right: &Datum, mode: Option<CollateMode>) -> Result<bool> {
    let ord = match mode {
        Some(mode) => compare_under(mode, left, right)?,
        None => left.compare(right),
    };
    Ok(match op {
        Op::Eq => ord.is_eq(),
        Op::Ne => !ord.is_eq(),
        Op::Lt => ord.is_lt(),
        Op::Le => ord.is_le(),
        Op::Gt => ord.is_gt(),
        Op::Ge => ord.is_ge(),
        _ => false,
    })
}

/// Explicit `COLLATE` on the first output expression of a subquery
/// (`SELECT a COLLATE utf8mb4_general_ci FROM …`). TiDB derives the
/// IN / ANY / ALL comparison collation from that field type, so the explicit
/// collation decides the comparison even when the outer column uses another
/// one.
fn subquery_output_collation(query: &ResultSetNode) -> Option<CollateMode> {
    let select = match query {
        ResultSetNode::Select(select) => select,
        ResultSetNode::SetOpr(set) => &set.first,
    };
    /// Unwrap transparent collation/cast wrappers to find `expr COLLATE name`.
    fn explicit_collation(expr: &ExprNode) -> Option<String> {
        match expr {
            ExprNode::Func(func)
                if func.name.eq_ignore_ascii_case("__collate")
                    || func.name.eq_ignore_ascii_case("collate") =>
            {
                func.args.get(1).and_then(|arg| match arg {
                    ExprNode::Value(value) => match &value.datum {
                        Datum::Bytes(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
                        _ => None,
                    },
                    _ => None,
                })
            }
            ExprNode::Cast(cast) => explicit_collation(&cast.expr),
            _ => None,
        }
    }
    let field = select.fields.first()?;
    explicit_collation(&field.expr).map(|collation| CollateMode::from_name(&collation))
}

fn eval_scalar_subquery(
    sub: &ScalarSubqueryExpr,
    ctx: &ApplyCtx,
    cache: &mut HashMap<String, QueryResult>,
) -> Result<Datum> {
    let inner = bind_result_set(&sub.query, ctx)?;
    let result = run_result_set(&inner, ctx, cache)?;
    if result.rows.len() > 1 {
        return Err(Error::new(
            ERR_SUBQUERY_NO_1_ROW,
            "Subquery returns more than 1 row",
        ));
    }
    Ok(result
        .rows
        .first()
        .and_then(|row| row.first())
        .cloned()
        .unwrap_or(Datum::Null))
}

/// TiDB encodes a correlated column referenced inside a pushed-down inner
/// filter as a coprocessor constant. `types.Datum` has no JSON constant kind,
/// so a non-null cor­related JSON column in a pushed `IS NULL` filter makes
/// `ExpressionsToPBList` fail with ErrInternal 1815. Mirror that failure
/// instead of silently evaluating the predicate locally.
fn validate_pushed_correlated_json(
    query: &ResultSetNode,
    ctx: &ApplyCtx,
    outer_tables: &[String],
    outer_cols: &[String],
) -> Result<()> {
    match query {
        ResultSetNode::Select(select) => {
            validate_select_correlated_json(select, ctx, outer_tables, outer_cols)
        }
        ResultSetNode::SetOpr(set) => {
            validate_select_correlated_json(&set.first, ctx, outer_tables, outer_cols)?;
            for (_, select) in &set.rest {
                validate_select_correlated_json(select, ctx, outer_tables, outer_cols)?;
            }
            Ok(())
        }
    }
}

fn validate_select_correlated_json(
    select: &SelectStmt,
    ctx: &ApplyCtx,
    outer_tables: &[String],
    outer_cols: &[String],
) -> Result<()> {
    let mut inner_tables: Vec<String> = Vec::new();
    for t in select.join_tables() {
        let mut push = |name: &str| {
            if !inner_tables
                .iter()
                .any(|n: &String| n.eq_ignore_ascii_case(name))
            {
                inner_tables.push(name.to_string());
            }
        };
        push(&t.name);
        let cte_name = t.resolve_name();
        if t.physical.is_none()
            && (select
                .with
                .as_ref()
                .is_some_and(|with| with.find(cte_name).is_some()))
        {
            push(cte_name);
        }
    }
    let mut inner_cols = inner_columns(select, ctx, &HashMap::new());
    if let Some(with) = &select.with {
        for cte in &with.ctes {
            inner_cols.extend(cte_output_names(cte));
        }
    }
    let scope = ValidateScope {
        inner_tables: &inner_tables,
        inner_cols: &inner_cols,
        outer_tables,
        outer_cols,
    };
    if let Some(selection) = &select.selection {
        validate_expr_correlated_json(selection, ctx, &scope)?;
    }
    if let Some(having) = &select.having {
        validate_expr_correlated_json(having, ctx, &scope)?;
    }
    for field in &select.fields {
        validate_expr_correlated_json(&field.expr, ctx, &scope)?;
    }
    for item in &select.order_by {
        validate_expr_correlated_json(&item.expr, ctx, &scope)?;
    }
    for expr in &select.group_by {
        validate_expr_correlated_json(expr, ctx, &scope)?;
    }
    Ok(())
}

struct ValidateScope<'a> {
    inner_tables: &'a [String],
    inner_cols: &'a [String],
    outer_tables: &'a [String],
    outer_cols: &'a [String],
}

fn validate_expr_correlated_json(
    expr: &ExprNode,
    ctx: &ApplyCtx,
    scope: &ValidateScope<'_>,
) -> Result<()> {
    let nested_scope = |scope: &ValidateScope<'_>| -> (Vec<String>, Vec<String>) {
        let mut tables = scope.inner_tables.to_vec();
        tables.extend(scope.outer_tables.iter().cloned());
        let mut cols = scope.inner_cols.to_vec();
        cols.extend(scope.outer_cols.iter().cloned());
        (tables, cols)
    };
    match expr {
        ExprNode::IsNull(is_null) => {
            if let ExprNode::Column(col) = is_null.expr.as_ref() {
                validate_correlated_json_isnull(col, ctx, scope)?;
            }
            validate_expr_correlated_json(&is_null.expr, ctx, scope)?;
        }
        ExprNode::Binary(bin) => {
            validate_expr_correlated_json(&bin.left, ctx, scope)?;
            validate_expr_correlated_json(&bin.right, ctx, scope)?;
        }
        ExprNode::Unary(unary) => validate_expr_correlated_json(&unary.expr, ctx, scope)?,
        ExprNode::Func(func) => {
            if func.name.eq_ignore_ascii_case("isnull")
                && let Some(ExprNode::Column(col)) = func.args.first()
            {
                validate_correlated_json_isnull(col, ctx, scope)?;
            }
            for arg in &func.args {
                validate_expr_correlated_json(arg, ctx, scope)?;
            }
        }
        ExprNode::Cast(cast) => validate_expr_correlated_json(&cast.expr, ctx, scope)?,
        ExprNode::InList(list) => {
            validate_expr_correlated_json(&list.expr, ctx, scope)?;
            for item in &list.list {
                validate_expr_correlated_json(item, ctx, scope)?;
            }
        }
        ExprNode::Between(between) => {
            validate_expr_correlated_json(&between.expr, ctx, scope)?;
            validate_expr_correlated_json(&between.low, ctx, scope)?;
            validate_expr_correlated_json(&between.high, ctx, scope)?;
        }
        ExprNode::Like(like) => {
            validate_expr_correlated_json(&like.expr, ctx, scope)?;
            validate_expr_correlated_json(&like.pattern, ctx, scope)?;
        }
        ExprNode::Case(case) => {
            if let Some(operand) = &case.operand {
                validate_expr_correlated_json(operand, ctx, scope)?;
            }
            for (when, then) in &case.when_then {
                validate_expr_correlated_json(when, ctx, scope)?;
                validate_expr_correlated_json(then, ctx, scope)?;
            }
            if let Some(else_expr) = &case.else_expr {
                validate_expr_correlated_json(else_expr, ctx, scope)?;
            }
        }
        ExprNode::Row(row) => {
            for item in &row.exprs {
                validate_expr_correlated_json(item, ctx, scope)?;
            }
        }
        ExprNode::Exists(exists) => {
            let (tables, cols) = nested_scope(scope);
            validate_pushed_correlated_json(&exists.query, ctx, &tables, &cols)?;
        }
        ExprNode::InSubquery(sub) => {
            validate_expr_correlated_json(&sub.expr, ctx, scope)?;
            let (tables, cols) = nested_scope(scope);
            validate_pushed_correlated_json(&sub.query, ctx, &tables, &cols)?;
        }
        ExprNode::QuantifiedCmp(cmp) => {
            validate_expr_correlated_json(&cmp.expr, ctx, scope)?;
            let (tables, cols) = nested_scope(scope);
            validate_pushed_correlated_json(&cmp.query, ctx, &tables, &cols)?;
        }
        ExprNode::ScalarSubquery(sub) => {
            let (tables, cols) = nested_scope(scope);
            validate_pushed_correlated_json(&sub.query, ctx, &tables, &cols)?;
        }
        ExprNode::Window(window) => {
            for arg in &window.args {
                validate_expr_correlated_json(arg, ctx, scope)?;
            }
        }
        ExprNode::Value(_) | ExprNode::Column(_) => {}
    }
    Ok(())
}

fn validate_correlated_json_isnull(
    col: &ColumnNameExpr,
    ctx: &ApplyCtx,
    scope: &ValidateScope<'_>,
) -> Result<()> {
    let is_local = column_is_inner(col, scope.inner_tables, scope.inner_cols);
    let is_intermediate = column_is_enclosing(
        col,
        &ApplyCtx {
            domain: Arc::clone(&ctx.domain),
            current_db: ctx.current_db.clone(),
            txn: Arc::clone(&ctx.txn),
            outer_table: ctx.outer_table.clone(),
            outer_with: ctx.outer_with.clone(),
            runner: Arc::clone(&ctx.runner),
            outer_schema: ctx.outer_schema.clone(),
            outer_row: ctx.outer_row.clone(),
            enclosing_tables: scope.outer_tables.to_vec(),
            enclosing_cols: scope.outer_cols.to_vec(),
        },
    );
    if !is_local
        && !is_intermediate
        && let Some(datum) = lookup_outer(col, ctx)
        && !datum.is_null()
        && outer_column_is_json(col, ctx)
    {
        let qualified = qualified_outer_column(col, ctx);
        return Err(Error::new(
            1815,
            format!(
                "expression isnull(cast({qualified}, var_string(4294967295))) cannot be pushed down"
            ),
        ));
    }
    Ok(())
}

fn bare_outer_name(name: &str) -> String {
    let clean = name.replace('`', "");
    clean
        .strip_prefix('\u{1}')
        .unwrap_or(clean.as_str())
        .to_string()
}

fn qualified_outer_column(col: &ColumnNameExpr, ctx: &ApplyCtx) -> String {
    let matches = |name: &str| -> Option<String> {
        let bare = bare_outer_name(name);
        let parts: Vec<&str> = bare.split('.').collect();
        let tail = parts.last().copied().unwrap_or("");
        if !tail.eq_ignore_ascii_case(&col.name) {
            return None;
        }
        if let Some(table) = &col.table
            && (parts.len() < 2 || !parts[parts.len() - 2].eq_ignore_ascii_case(table))
        {
            return None;
        }
        Some(match parts.len() {
            2 => format!("{}.{}", ctx.current_db, bare),
            _ => bare,
        })
    };
    ctx.outer_schema
        .iter()
        .find_map(|name| matches(name))
        .unwrap_or_else(|| match &col.table {
            Some(table) => format!("{}.{}.{}", ctx.current_db, table, col.name),
            None => format!("{}.{}", ctx.current_db, col.name),
        })
}

fn col_outer_table<'a>(col: &'a ColumnNameExpr, ctx: &'a ApplyCtx) -> Option<&'a str> {
    if let Some(table) = col.table.as_deref() {
        return Some(table);
    }
    if let Some(table) = ctx.outer_table.as_deref() {
        return Some(table);
    }
    None
}

fn outer_column_is_json(col: &ColumnNameExpr, ctx: &ApplyCtx) -> bool {
    let Some(schema_name) = ctx
        .outer_schema
        .iter()
        .find(|name| {
            let bare = bare_outer_name(name);
            let parts: Vec<&str> = bare.split('.').collect();
            let tail = parts.last().copied().unwrap_or("");
            if !tail.eq_ignore_ascii_case(&col.name) {
                return false;
            }
            match &col.table {
                Some(table) => {
                    parts.len() < 2 || parts[parts.len() - 2].eq_ignore_ascii_case(table)
                }
                None => true,
            }
        })
        .map(|name| bare_outer_name(name))
    else {
        return false;
    };
    let parts: Vec<&str> = schema_name.split('.').collect();
    let (db, table, column) = match parts.as_slice() {
        [db, table, col] => (*db, *table, *col),
        [table, col] => (ctx.current_db.as_str(), *table, *col),
        [col_name] => {
            let Some(table) = col_outer_table(col, ctx) else {
                return false;
            };
            (ctx.current_db.as_str(), table, *col_name)
        }
        _ => return false,
    };
    ctx.domain
        .infoschema()
        .table_by_name(db, table)
        .and_then(|info| {
            info.columns
                .iter()
                .find(|c| c.name.o().eq_ignore_ascii_case(column))
        })
        .is_some_and(|c| c.field_type.tp == sealdb_types::field_type::TYPE_JSON)
}

fn bind_result_set(query: &ResultSetNode, ctx: &ApplyCtx) -> Result<ResultSetNode> {
    validate_pushed_correlated_json(query, ctx, &[], &[])?;
    match query {
        ResultSetNode::Select(select) => Ok(ResultSetNode::Select(bind_select(select, ctx)?)),
        ResultSetNode::SetOpr(set) => {
            let mut rest = Vec::with_capacity(set.rest.len());
            for (op, select) in &set.rest {
                rest.push((*op, bind_select(select, ctx)?));
            }
            Ok(ResultSetNode::SetOpr(SetOprStmt {
                first: bind_select(&set.first, ctx)?,
                rest,
                order_by: set.order_by.clone(),
                limit: set.limit,
                offset: set.offset,
                with: set.with.clone(),
                text: set.text.clone(),
            }))
        }
    }
}

fn bind_select(select: &SelectStmt, ctx: &ApplyCtx) -> Result<SelectStmt> {
    bind_select_with_cte_schemas(select, ctx, &HashMap::new())
}

fn bind_select_with_cte_schemas(
    select: &SelectStmt,
    ctx: &ApplyCtx,
    prior_ctes: &HashMap<String, Vec<String>>,
) -> Result<SelectStmt> {
    // A query's own columns are qualified by the alias (`FROM t t1` → t1.x).
    // Once aliased, the physical name is only a valid qualifier for CTEs, whose
    // corpus queries sometimes reference the CTE name instead of the alias.
    // Every FROM / JOIN table is inner, not just the leading one: a correlated
    // condition over `FROM t1, t3` must keep `t3.x` on the inner side.
    let mut inner_tables: Vec<String> = Vec::new();
    for t in select.join_tables() {
        let mut push = |name: &str| {
            if !inner_tables.iter().any(|n| n.eq_ignore_ascii_case(name)) {
                inner_tables.push(name.to_string());
            }
        };
        push(&t.name);
        let cte_name = t.resolve_name();
        // An alias hides the table / CTE name (`FROM cte1 dt1` → only
        // `dt1.x` qualifies; `cte1.x` is an outer reference).
        let is_cte = t.physical.is_none()
            && (prior_ctes.contains_key(&cte_name.to_ascii_lowercase())
                || select
                    .with
                    .as_ref()
                    .is_some_and(|with| with.find(cte_name).is_some()));
        if is_cte {
            push(cte_name);
        }
    }
    let mut inner_cols = inner_columns(select, ctx, prior_ctes);
    // CTE output names count as inner so `WHERE b=a` keeps `b` on the CTE.
    if let Some(with) = &select.with {
        for cte in &with.ctes {
            inner_cols.extend(cte_output_names(cte));
        }
    }
    if let Some(with) = &ctx.outer_with {
        for cte in &with.ctes {
            inner_cols.extend(cte_columns_with(cte, with, ctx));
        }
    }
    let mut out = select.clone();
    // Attach outer WITH when the subquery references those CTEs (no_decorrelate
    // EXISTS over a WITH recursive cte1 defined on the outer SELECT).
    out.with = match (&select.with, &ctx.outer_with) {
        (Some(inner), Some(outer)) => Some(bind_with(&merge_with_clauses(outer, inner), ctx)?),
        (Some(inner), None) => Some(bind_with(inner, ctx)?),
        (None, Some(outer)) => Some(bind_with(outer, ctx)?),
        (None, None) => None,
    };
    if let Some(with) = &out.with {
        for cte in &with.ctes {
            inner_cols.extend(cte_columns_with(cte, with, ctx));
        }
    }
    out.fields = select
        .fields
        .iter()
        .map(|field| SelectField {
            expr: bind_expr(&field.expr, ctx, inner_tables.as_slice(), &inner_cols),
            as_name: field.as_name.clone(),
            orig_text: field.orig_text.clone(),
        })
        .collect();
    out.selection = select
        .selection
        .as_ref()
        .map(|expr| bind_expr(expr, ctx, inner_tables.as_slice(), &inner_cols));
    out.having = select
        .having
        .as_ref()
        .map(|expr| bind_expr(expr, ctx, inner_tables.as_slice(), &inner_cols));
    out.group_by = select
        .group_by
        .iter()
        .map(|expr| bind_expr(expr, ctx, inner_tables.as_slice(), &inner_cols))
        .collect();
    for item in &mut out.order_by {
        item.expr = bind_expr(&item.expr, ctx, inner_tables.as_slice(), &inner_cols);
    }
    Ok(out)
}

fn merge_with_clauses(outer: &WithClause, inner: &WithClause) -> WithClause {
    let mut ctes = outer.ctes.clone();
    for cte in &inner.ctes {
        if !ctes.iter().any(|c| c.name.eq_ignore_ascii_case(&cte.name)) {
            ctes.push(cte.clone());
        }
    }
    WithClause {
        is_recursive: outer.is_recursive || inner.is_recursive,
        ctes,
    }
}

fn bind_with(with: &WithClause, ctx: &ApplyCtx) -> Result<WithClause> {
    let mut ctes = Vec::with_capacity(with.ctes.len());
    // CTE bodies must not re-attach the very WITH being bound: a body without
    // its own WITH would otherwise pull `ctx.outer_with` in again and recurse
    // forever (`WITH cte AS (SELECT …) SELECT … WHERE CASE … (SELECT … FROM cte)`).
    // Outer projection values are already substituted into the caller's plan.
    let body_ctx = ApplyCtx {
        domain: Arc::clone(&ctx.domain),
        current_db: ctx.current_db.clone(),
        txn: Arc::clone(&ctx.txn),
        outer_table: ctx.outer_table.clone(),
        outer_with: None,
        runner: Arc::clone(&ctx.runner),
        outer_schema: ctx.outer_schema.clone(),
        outer_row: ctx.outer_row.clone(),
        enclosing_tables: ctx.enclosing_tables.clone(),
        enclosing_cols: ctx.enclosing_cols.clone(),
    };
    let ctx = &body_ctx;
    // Sibling CTEs: later bodies see earlier output cols as inner so
    // `qn2 AS (SELECT 3*a FROM qn)` keeps `a` on qn (not outer correlation).
    let mut prior: HashMap<String, Vec<String>> = HashMap::new();
    for cte in &with.ctes {
        // The CTE's own output names are inner while binding its body, so a
        // recursive arm keeps `c1` on the CTE instead of the outer row.
        prior.insert(cte.name.to_ascii_lowercase(), cte_output_names(cte));
        let mut bound = cte.clone();
        bound.query = Box::new(bind_select_with_cte_schemas(&cte.query, ctx, &prior)?);
        if let Some((op, rec)) = &cte.recursive {
            bound.recursive = Some((*op, bind_select_with_cte_schemas(rec, ctx, &prior)?));
        }
        let mut rest = Vec::with_capacity(cte.set_rest.len());
        for (op, select) in &cte.set_rest {
            rest.push((*op, bind_select_with_cte_schemas(select, ctx, &prior)?));
        }
        bound.set_rest = rest;
        prior.insert(cte.name.to_ascii_lowercase(), cte_output_names(&bound));
        ctes.push(bound);
    }
    Ok(WithClause {
        is_recursive: with.is_recursive,
        ctes,
    })
}

fn cte_output_names(cte: &CommonTableExpression) -> Vec<String> {
    if !cte.col_name_list.is_empty() {
        return cte.col_name_list.clone();
    }
    let mut names = Vec::new();
    for field in &cte.query.fields {
        if let Some(name) = &field.as_name
            && !name.is_empty()
        {
            names.push(name.clone());
        } else if let ExprNode::Column(c) = &field.expr {
            names.push(c.name.clone());
        }
    }
    names
}

fn cte_columns_with(cte: &CommonTableExpression, with: &WithClause, ctx: &ApplyCtx) -> Vec<String> {
    if !cte.col_name_list.is_empty() {
        return cte.col_name_list.clone();
    }
    let mut query = (*cte.query).clone();
    query.with = with.body_scope(&cte.name);
    if query.with.is_none()
        && !with
            .ctes
            .iter()
            .all(|c| c.name.eq_ignore_ascii_case(&cte.name))
    {
        query.with = Some(with.clone());
    }
    crate::builder::query_output_column_names(&query, &ctx.domain, &ctx.current_db)
}

fn inner_columns(
    select: &SelectStmt,
    ctx: &ApplyCtx,
    prior_ctes: &HashMap<String, Vec<String>>,
) -> Vec<String> {
    let Some(from) = &select.from else {
        return Vec::new();
    };
    let cte_key = from.resolve_name().to_ascii_lowercase();
    if let Some(cols) = prior_ctes.get(&cte_key) {
        return cols.clone();
    }
    if let Some(with) = &select.with
        && let Some(cte) = with.find(from.resolve_name())
    {
        return cte_output_names(cte);
    }
    if let Some(with) = &ctx.outer_with
        && let Some(cte) = with.find(from.resolve_name())
    {
        return cte_columns_with(cte, with, ctx);
    }
    let (schema, name) = from.qualified(&ctx.current_db);
    ctx.domain
        .infoschema()
        .table_by_name(&schema, &name)
        .map(|info| {
            info.columns
                .iter()
                .map(|col| col.name.o().to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn bind_expr(
    expr: &ExprNode,
    ctx: &ApplyCtx,
    inner_tables: &[String],
    inner_cols: &[String],
) -> ExprNode {
    match expr {
        ExprNode::Column(col) => bind_column(col, ctx, inner_tables, inner_cols),
        ExprNode::Binary(bin) => ExprNode::Binary(BinaryOpExpr {
            op: bin.op,
            left: Box::new(bind_expr(&bin.left, ctx, inner_tables, inner_cols)),
            right: Box::new(bind_expr(&bin.right, ctx, inner_tables, inner_cols)),
            single_cnf_item: false,
        }),
        ExprNode::Unary(unary) => ExprNode::Unary(UnaryOpExpr {
            op: unary.op,
            expr: Box::new(bind_expr(&unary.expr, ctx, inner_tables, inner_cols)),
        }),
        ExprNode::Func(func) => ExprNode::Func(FuncCallExpr {
            name: func.name.clone(),
            args: func
                .args
                .iter()
                .map(|arg| bind_expr(arg, ctx, inner_tables, inner_cols))
                .collect(),
            distinct: func.distinct,
            order_by: Vec::new(),
            separator: None,
        }),
        ExprNode::Cast(cast) => ExprNode::Cast(FuncCastExpr {
            expr: Box::new(bind_expr(&cast.expr, ctx, inner_tables, inner_cols)),
            target: cast.target.clone(),
            json: cast.json,
        }),
        ExprNode::InList(list) => ExprNode::InList(InListExpr {
            expr: Box::new(bind_expr(&list.expr, ctx, inner_tables, inner_cols)),
            not: list.not,
            list: list
                .list
                .iter()
                .map(|item| bind_expr(item, ctx, inner_tables, inner_cols))
                .collect(),
        }),
        ExprNode::Between(between) => ExprNode::Between(BetweenExpr {
            expr: Box::new(bind_expr(&between.expr, ctx, inner_tables, inner_cols)),
            not: between.not,
            low: Box::new(bind_expr(&between.low, ctx, inner_tables, inner_cols)),
            high: Box::new(bind_expr(&between.high, ctx, inner_tables, inner_cols)),
        }),
        ExprNode::Like(like) => ExprNode::Like(PatternLikeExpr {
            expr: Box::new(bind_expr(&like.expr, ctx, inner_tables, inner_cols)),
            not: like.not,
            pattern: Box::new(bind_expr(&like.pattern, ctx, inner_tables, inner_cols)),
            ci: like.ci,
        }),
        ExprNode::IsNull(is_null) => ExprNode::IsNull(IsNullExpr {
            expr: Box::new(bind_expr(&is_null.expr, ctx, inner_tables, inner_cols)),
            not: is_null.not,
        }),
        ExprNode::Case(case) => ExprNode::Case(CaseExpr {
            operand: case
                .operand
                .as_ref()
                .map(|operand| Box::new(bind_expr(operand, ctx, inner_tables, inner_cols))),
            when_then: case
                .when_then
                .iter()
                .map(|(when, then)| {
                    (
                        bind_expr(when, ctx, inner_tables, inner_cols),
                        bind_expr(then, ctx, inner_tables, inner_cols),
                    )
                })
                .collect(),
            else_expr: case
                .else_expr
                .as_ref()
                .map(|branch| Box::new(bind_expr(branch, ctx, inner_tables, inner_cols))),
        }),
        // Nested subqueries are bound too: an inner subquery may correlate with
        // this query's row (`… WHERE b > (SELECT … WHERE c > (SELECT ref.a …))`),
        // and that reference must be substituted while this scope is available.
        ExprNode::Exists(exists) => ExprNode::Exists(ExistsExpr {
            not: exists.not,
            query: Box::new(bind_nested_query(
                &exists.query,
                &nested_ctx(ctx, inner_tables, inner_cols),
            )),
        }),
        ExprNode::InSubquery(sub) => ExprNode::InSubquery(InSubqueryExpr {
            expr: Box::new(bind_expr(&sub.expr, ctx, inner_tables, inner_cols)),
            not: sub.not,
            query: Box::new(bind_nested_query(
                &sub.query,
                &nested_ctx(ctx, inner_tables, inner_cols),
            )),
            all_ne: sub.all_ne,
        }),
        ExprNode::QuantifiedCmp(cmp) => ExprNode::QuantifiedCmp(QuantifiedCmpExpr {
            expr: Box::new(bind_expr(&cmp.expr, ctx, inner_tables, inner_cols)),
            op: cmp.op,
            all: cmp.all,
            query: Box::new(bind_nested_query(
                &cmp.query,
                &nested_ctx(ctx, inner_tables, inner_cols),
            )),
        }),
        ExprNode::ScalarSubquery(sub) => ExprNode::ScalarSubquery(ScalarSubqueryExpr {
            query: Box::new(bind_nested_query(
                &sub.query,
                &nested_ctx(ctx, inner_tables, inner_cols),
            )),
        }),
        ExprNode::Row(row) => ExprNode::Row(RowExpr {
            exprs: row
                .exprs
                .iter()
                .map(|item| bind_expr(item, ctx, inner_tables, inner_cols))
                .collect(),
        }),
        other => other.clone(),
    }
}

/// Scope for binding a subquery nested in this one: this query's tables are
/// enclosing scopes for it, so its references to them stay column references.
fn nested_ctx(ctx: &ApplyCtx, inner_tables: &[String], inner_cols: &[String]) -> ApplyCtx {
    let mut enclosing_tables = inner_tables.to_vec();
    enclosing_tables.extend(ctx.enclosing_tables.iter().cloned());
    let mut enclosing_cols = inner_cols.to_vec();
    enclosing_cols.extend(ctx.enclosing_cols.iter().cloned());
    ApplyCtx {
        domain: Arc::clone(&ctx.domain),
        current_db: ctx.current_db.clone(),
        txn: Arc::clone(&ctx.txn),
        outer_table: ctx.outer_table.clone(),
        outer_with: ctx.outer_with.clone(),
        runner: Arc::clone(&ctx.runner),
        outer_schema: ctx.outer_schema.clone(),
        outer_row: ctx.outer_row.clone(),
        enclosing_tables,
        enclosing_cols,
    }
}

/// Bind a subquery body in the enclosing scope; on failure keep it unchanged so
/// planning still reports the original error rather than a nested one.
fn bind_nested_query(query: &ResultSetNode, ctx: &ApplyCtx) -> ResultSetNode {
    bind_result_set(query, ctx).unwrap_or_else(|_| query.clone())
}

fn bind_column(
    col: &ColumnNameExpr,
    ctx: &ApplyCtx,
    inner_tables: &[String],
    inner_cols: &[String],
) -> ExprNode {
    if column_is_inner(col, inner_tables, inner_cols) || column_is_enclosing(col, ctx) {
        return ExprNode::Column(col.clone());
    }
    if let Some(value) = lookup_outer(col, ctx) {
        return ExprNode::Value(ValueExpr { datum: value });
    }
    ExprNode::Column(col.clone())
}

fn column_is_inner(col: &ColumnNameExpr, inner_tables: &[String], inner_cols: &[String]) -> bool {
    if let Some(table) = &col.table {
        if inner_tables
            .iter()
            .any(|inner| inner.eq_ignore_ascii_case(table))
        {
            return true;
        }
        return false;
    }
    inner_cols
        .iter()
        .any(|name| name.eq_ignore_ascii_case(&col.name))
}

fn column_is_enclosing(col: &ColumnNameExpr, ctx: &ApplyCtx) -> bool {
    if let Some(table) = &col.table {
        return ctx
            .enclosing_tables
            .iter()
            .any(|inner| inner.eq_ignore_ascii_case(table));
    }
    ctx.enclosing_cols
        .iter()
        .any(|name| name.eq_ignore_ascii_case(&col.name))
}

fn lookup_outer(col: &ColumnNameExpr, ctx: &ApplyCtx) -> Option<Datum> {
    // Outer schemas render columns as `t.c` or `db.t.c`; a qualifier is a hit
    // when the schema entry is that qualified name or ends with it, whatever
    // table the subquery's outer FROM started with.
    let bare = |s: &str| s.replace('`', "");
    let matches = |name: &str| -> bool {
        let name = bare(name);
        let name = name.as_str();
        if let Some(table) = &col.table {
            let qualified = format!("{table}.{}", col.name);
            name.eq_ignore_ascii_case(&qualified)
                // SELECT-list / aggregate schemas carry bare names.
                || name.eq_ignore_ascii_case(&col.name)
                || name
                    .rsplit_once('.')
                    .is_some_and(|(head, tail)| {
                        tail.eq_ignore_ascii_case(&col.name)
                            && head
                                .rsplit_once('.')
                                .map(|(_, t)| t.eq_ignore_ascii_case(table))
                                .unwrap_or_else(|| head.eq_ignore_ascii_case(table))
                    })
        } else {
            name.eq_ignore_ascii_case(&col.name)
                || name
                    .rsplit_once('.')
                    .is_some_and(|(_, tail)| tail.eq_ignore_ascii_case(&col.name))
        }
    };
    ctx.outer_schema
        .iter()
        .position(|name| matches(name))
        .and_then(|idx| ctx.outer_row.get(idx).cloned())
}

fn run_result_set(
    query: &ResultSetNode,
    ctx: &ApplyCtx,
    cache: &mut HashMap<String, QueryResult>,
) -> Result<QueryResult> {
    let key = restore_result_set(query)?;
    if let Some(hit) = cache.get(&key) {
        return Ok(hit.clone());
    }
    let stmt = match query {
        ResultSetNode::Select(select) => Statement::Select(select.clone()),
        ResultSetNode::SetOpr(set) => Statement::SetOpr(set.clone()),
    };
    let result = (ctx.runner)(&stmt, &ctx.domain, &ctx.current_db, &ctx.txn)?;
    cache.insert(key, result.clone());
    Ok(result)
}

fn restore_result_set(query: &ResultSetNode) -> Result<String> {
    let mut ctx = sealdb_parser::format::RestoreCtx::new();
    query.restore(&mut ctx)?;
    Ok(ctx.into_string())
}

fn bool_datum(v: bool) -> Datum {
    Datum::I64(i64::from(v))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::exec::Executor;
    use sealdb_kv::Storage;
    use sealdb_parser::Parser;

    struct ChunkedExec {
        schema: Vec<String>,
        chunks: Vec<Vec<Vec<Datum>>>,
        idx: usize,
    }

    impl ChunkedExec {
        fn new(schema: Vec<String>, rows: Vec<Vec<Datum>>, chunk_size: usize) -> Self {
            Self {
                schema,
                chunks: rows.chunks(chunk_size).map(|c| c.to_vec()).collect(),
                idx: 0,
            }
        }
    }

    impl Executor for ChunkedExec {
        fn open(&mut self) -> Result<()> {
            self.idx = 0;
            Ok(())
        }

        fn next(&mut self) -> Result<Option<Chunk>> {
            if self.idx >= self.chunks.len() {
                return Ok(None);
            }
            let rows = &self.chunks[self.idx];
            self.idx += 1;
            let mut chunk = Chunk::new(self.schema.len(), rows.len());
            for row in rows {
                chunk.append_row(row.clone());
            }
            Ok(Some(chunk))
        }

        fn close(&mut self) -> Result<()> {
            Ok(())
        }

        fn schema(&self) -> &[String] {
            &self.schema
        }
    }

    fn chunk_rows(chunk: &Chunk) -> Vec<Vec<Datum>> {
        (0..chunk.num_rows()).map(|i| chunk.get_row(i)).collect()
    }

    fn selection_of(sql: &str) -> ExprNode {
        let stmt = Parser::new().parse_one_stmt(sql).unwrap();
        stmt.as_select().unwrap().selection.clone().unwrap()
    }

    #[test]
    fn test_apply_streams_outer_chunks() {
        let domain = Arc::new(Domain::new());
        let txn = Arc::new(TxnHandle::new(domain.begin().unwrap()));
        let schema = vec!["t.id".to_string(), "t.name".to_string()];
        let rows = vec![
            vec![Datum::I64(1), Datum::Bytes(b"a".to_vec())],
            vec![Datum::I64(2), Datum::Bytes(b"b".to_vec())],
            vec![Datum::I64(3), Datum::Bytes(b"c".to_vec())],
        ];
        let mut apply = NestedLoopApplyExec::new(
            selection_of("SELECT * FROM t WHERE EXISTS (SELECT 1)"),
            Box::new(ChunkedExec::new(schema.clone(), rows.clone(), 2)),
            Arc::clone(&domain),
            "test",
            Arc::clone(&txn),
            Some("t".to_string()),
            None,
            crate::builder::subquery_runner(),
        );
        apply.open().unwrap();
        // Outer child produces 2 rows + 1 row chunks; each is filtered and
        // returned immediately instead of accumulating in `open()`.
        let first = apply.next().unwrap().unwrap();
        assert_eq!(first.num_rows(), 2);
        let second = apply.next().unwrap().unwrap();
        assert_eq!(second.num_rows(), 1);
        assert!(apply.next().unwrap().is_none());
        assert_eq!(chunk_rows(&first)[0][0], Datum::I64(1));
        assert_eq!(chunk_rows(&second)[0][0], Datum::I64(3));
    }

    #[test]
    fn test_apply_filters_out_all_rows_returns_none() {
        let domain = Arc::new(Domain::new());
        let txn = Arc::new(TxnHandle::new(domain.begin().unwrap()));
        let schema = vec!["t.id".to_string()];
        let rows = vec![vec![Datum::I64(1)], vec![Datum::I64(2)]];
        let mut apply = NestedLoopApplyExec::new(
            selection_of("SELECT * FROM t WHERE EXISTS (SELECT 1 WHERE 1 = 0)"),
            Box::new(ChunkedExec::new(schema, rows, 1)),
            Arc::clone(&domain),
            "test",
            Arc::clone(&txn),
            Some("t".to_string()),
            None,
            crate::builder::subquery_runner(),
        );
        apply.open().unwrap();
        assert!(apply.next().unwrap().is_none());
    }

    #[test]
    fn test_lateral_apply_streams_outer_chunks() {
        let domain = Arc::new(Domain::new());
        let txn = Arc::new(TxnHandle::new(domain.begin().unwrap()));
        let schema = vec!["t.id".to_string(), "t.name".to_string()];
        let rows = vec![
            vec![Datum::I64(1), Datum::Bytes(b"a".to_vec())],
            vec![Datum::I64(2), Datum::Bytes(b"b".to_vec())],
            vec![Datum::I64(3), Datum::Bytes(b"c".to_vec())],
        ];
        let stmt = Parser::new().parse_one_stmt("SELECT 1").unwrap();
        let inner_select = stmt.as_select().cloned().unwrap();
        let mut lateral = LateralApplyExec::new(
            Box::new(ChunkedExec::new(schema, rows, 2)),
            inner_select,
            "lat".to_string(),
            Vec::new(),
            None,
            vec!["t".to_string()],
            Arc::clone(&domain),
            "test",
            Arc::clone(&txn),
            crate::builder::subquery_runner(),
        );
        lateral.open().unwrap();
        assert_eq!(lateral.schema().len(), 3);
        let first = lateral.next().unwrap().unwrap();
        assert_eq!(first.num_rows(), 2);
        let second = lateral.next().unwrap().unwrap();
        assert_eq!(second.num_rows(), 1);
        assert!(lateral.next().unwrap().is_none());
        assert_eq!(chunk_rows(&first)[0][0], Datum::I64(1));
        assert_eq!(chunk_rows(&first)[0][2], Datum::I64(1));
        assert_eq!(chunk_rows(&second)[0][0], Datum::I64(3));
    }

    #[test]
    fn test_apply_uses_injected_subquery_runner() {
        let domain = Arc::new(Domain::new());
        let txn = Arc::new(TxnHandle::new(domain.begin().unwrap()));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_for_runner = Arc::clone(&calls);
        let runner: SubqueryRunner = Arc::new(move |_stmt, _domain, _db, _txn| {
            calls_for_runner.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(QueryResult {
                columns: vec!["one".to_string()],
                rows: vec![vec![Datum::I64(1)]],
                warnings: Vec::new(),
                affected_rows: 0,
                info: String::new(),
            })
        });
        let schema = vec!["t.id".to_string()];
        let rows = vec![vec![Datum::I64(7)], vec![Datum::I64(8)]];
        let mut apply = NestedLoopApplyExec::new(
            selection_of("SELECT * FROM t WHERE EXISTS (SELECT 1)"),
            Box::new(ChunkedExec::new(schema, rows, 2)),
            domain,
            "test",
            txn,
            Some("t".to_string()),
            None,
            runner,
        );
        apply.open().unwrap();
        let chunk = apply.next().unwrap().unwrap();
        assert_eq!(chunk.num_rows(), 2);
        // Uncorrelated subquery bodies are cached across outer rows.
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(apply.next().unwrap().is_none());
    }
}
