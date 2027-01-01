// core path: CTEExec for WITH, including WITH RECURSIVE UNION/UNION ALL
// (TiDB pkg/executor/cte.go). Completeness wave / not this feature:
// Nested WITH / qualified CTE names.
use crate::internal::exec::{Executor, QueryResult};
use sealdb_domain::Domain;
use sealdb_errno::{
    ERR_BAD_FIELD, ERR_CTE_MAX_RECURSION_DEPTH, ERR_CTE_RECURSIVE_FORBIDDEN_OPERATOR,
    ERR_DUP_FIELDNAME, ERR_INVALID_REQUIRES_SINGLE_REFERENCE, ERR_SUBQUERY_NO_1_ROW,
    ERR_UNSUPPORTED, ERR_VIEW_WRONG_LIST, ERR_WRONG_NUMBER_OF_COLUMNS_IN_SELECT, Error, Result,
};
use sealdb_kv::TxnHandle;
use sealdb_parser::ast::ddl::TableName;
use sealdb_parser::ast::expressions::{ColumnNameExpr, ExprNode, InListExpr, ValueExpr};
use sealdb_parser::ast::{
    ResultSetNode, SelectField, SelectLock, SelectLockWait, SelectStmt, SetOprType, Statement,
    WithClause,
};
use sealdb_types::Datum;
use sealdb_util::chunk::Chunk;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

/// TiDB session var `cte_max_recursion_depth` (default 1000). Stored process-wide
/// like `tidb_window_concurrency`; the itest runner executes suites serially.
static CTE_MAX_RECURSION_DEPTH: AtomicI64 = AtomicI64::new(1000);

pub fn set_cte_max_recursion_depth(depth: i64) {
    CTE_MAX_RECURSION_DEPTH.store(depth, Ordering::Relaxed);
}

pub fn cte_max_recursion_depth() -> i64 {
    CTE_MAX_RECURSION_DEPTH.load(Ordering::Relaxed)
}

/// Plans and executes a CTE statement against the active transaction. When the
/// last argument is `Some((name, rows))`, the statement runs inside the
/// planner's recursive-CTE row estimate scope (`with_recursive_cte_scope`).
/// `ExecutorBuilder` injects this so `cte.rs` never calls `PlanBuilder`
/// directly.
pub(crate) type CteRunner = Arc<
    dyn Fn(
            &Statement,
            &Arc<Domain>,
            &str,
            &Arc<TxnHandle>,
            Option<(&str, f64)>,
        ) -> Result<QueryResult>
        + Send
        + Sync,
>;

type CteWorking = (Vec<String>, Vec<Vec<Datum>>);

thread_local! {
    static WORKING: RefCell<HashMap<String, CteWorking>> = RefCell::new(HashMap::new());
    static SHARED: RefCell<(u32, HashMap<String, CteWorking>)> =
        RefCell::new((0, HashMap::new()));
}

/// Scope for statement-local CTETableReader reuse; nested runs keep the map.
pub fn with_shared_ctes<T>(f: impl FnOnce() -> T) -> T {
    SHARED.with(|cell| {
        cell.borrow_mut().0 += 1;
    });
    let out = f();
    SHARED.with(|cell| {
        let mut guard = cell.borrow_mut();
        guard.0 = guard.0.saturating_sub(1);
        if guard.0 == 0 {
            guard.1.clear();
        }
    });
    out
}

/// Isolate CTE share for correlated Apply subqueries so a recursive CTE bound
/// to outer row N cannot be reused for outer row N+1 (same CTE name, different
/// seed filter).
pub fn with_isolated_shared_ctes<T>(f: impl FnOnce() -> T) -> T {
    let saved = SHARED.with(|cell| {
        let mut guard = cell.borrow_mut();
        (guard.0, std::mem::take(&mut guard.1))
    });
    SHARED.with(|cell| {
        let mut guard = cell.borrow_mut();
        guard.0 = 0;
        guard.1.clear();
    });
    let out = with_shared_ctes(f);
    SHARED.with(|cell| {
        let mut guard = cell.borrow_mut();
        guard.0 = saved.0;
        guard.1 = saved.1;
    });
    out
}

fn shared_cte(name: &str) -> Option<CteWorking> {
    SHARED.with(|cell| {
        cell.borrow()
            .1
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.clone())
    })
}

fn store_shared_cte(name: &str, schema: Vec<String>, rows: Vec<Vec<Datum>>) {
    SHARED.with(|cell| {
        cell.borrow_mut().1.insert(name.to_string(), (schema, rows));
    });
}

fn check_duplicate_field_names(names: &[String]) -> Result<()> {
    let mut seen = HashSet::new();
    for name in names {
        // Join schemas may still carry `table.col`; TiDB derived-table
        // uniqueness is on the bare column name.
        let bare = name.rsplit('.').next().unwrap_or(name.as_str());
        let key = bare.to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        if !seen.insert(key) {
            return Err(Error::new(
                ERR_DUP_FIELDNAME,
                format!("Duplicate column name '{bare}'"),
            ));
        }
    }
    Ok(())
}

/// Evaluate `SELECT * FROM cte` against `with` (INSERT/UPDATE/DELETE JOIN sides).
pub fn eval_named_cte(
    name: &str,
    with: &WithClause,
    domain: &Arc<Domain>,
    current_db: &str,
    txn: &Arc<TxnHandle>,
    runner: &CteRunner,
) -> Result<QueryResult> {
    let select = SelectStmt {
        fields: vec![SelectField {
            hidden: false,
            orig_text: None,
            expr: ExprNode::Value(ValueExpr {
                datum: Datum::Bytes(b"*".to_vec()),
            }),
            as_name: None,
        }],
        from: Some(TableName::new(None, name)),
        joins: Vec::new(),
        from_item: None,
        selection: None,
        group_by: Vec::new(),
        with_rollup: false,
        having: None,
        order_by: Vec::new(),
        named_windows: Vec::new(),
        limit: None,
        offset: None,
        distinct: false,
        lock: SelectLock::None,
        lock_wait: SelectLockWait::Block,
        lock_of: Vec::new(),
        with: Some(with.clone()),
        text: String::new(),
        synthesized: false,
        into_outfile: false,
    };
    run_select(&select, domain, current_db, txn, runner, None)
}

/// Working rows for a recursive CTE, visible to TableReader as `FROM cte`.
pub fn working_cte(name: &str) -> Option<CteWorking> {
    WORKING.with(|cell| {
        cell.borrow()
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.clone())
    })
}

/// Recursive working set, else statement-shared CTE (sibling CTEs in mutual recursion).
pub fn lookup_cte_rows(name: &str) -> Option<CteWorking> {
    working_cte(name).or_else(|| shared_cte(name))
}

fn with_working_cte<T>(
    name: &str,
    schema: Vec<String>,
    rows: Vec<Vec<Datum>>,
    f: impl FnOnce() -> T,
) -> T {
    WORKING.with(|cell| {
        cell.borrow_mut().insert(name.to_string(), (schema, rows));
    });
    let out = f();
    WORKING.with(|cell| {
        cell.borrow_mut().remove(name);
    });
    out
}

/// Materializes a `WITH` query; recursive CTEs iterate `recursive` against
/// a TableReader working set published under `name`. Shared storage reuses
/// one materialization per statement (TiDB `CTETableReader`).
pub struct CTEExec {
    columns: Vec<String>,
    name: String,
    recursive: Vec<(SetOprType, SelectStmt)>,
    seed: Box<dyn Executor>,
    domain: Arc<Domain>,
    current_db: String,
    txn: Arc<TxnHandle>,
    runner: CteRunner,
    share: bool,
    /// Seed nested WITH reuses `name`; recursive working names stay seed output.
    shadow_same_name: bool,
    /// Outer LIMIT/OFFSET on a recursive CTE body.
    limit: Option<u64>,
    offset: Option<u64>,
    from_cache: bool,
    schema: Vec<String>,
    rows: Vec<Vec<Datum>>,
    emitted: bool,
}

impl CTEExec {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        columns: Vec<String>,
        name: String,
        recursive: Vec<(SetOprType, SelectStmt)>,
        seed: Box<dyn Executor>,
        domain: Arc<Domain>,
        current_db: impl Into<String>,
        txn: Arc<TxnHandle>,
        runner: CteRunner,
        share: bool,
        shadow_same_name: bool,
        limit: Option<u64>,
        offset: Option<u64>,
    ) -> Self {
        Self {
            columns,
            name,
            recursive,
            seed,
            domain,
            current_db: current_db.into(),
            txn,
            runner,
            share,
            shadow_same_name,
            limit,
            offset,
            from_cache: false,
            schema: Vec::new(),
            rows: Vec::new(),
            emitted: false,
        }
    }
}

impl Executor for CTEExec {
    fn open(&mut self) -> Result<()> {
        if self.share
            && let Some((schema, rows)) = shared_cte(&self.name)
        {
            self.schema = schema;
            self.rows = rows;
            self.from_cache = true;
            return Ok(());
        }
        self.seed.open()?;
        let seed_schema = self.seed.schema().to_vec();
        self.schema = seed_schema.clone();
        self.rows = collect_rows(&mut self.seed)?;
        if !self.columns.is_empty() {
            let width = self
                .rows
                .first()
                .map(|row| row.len())
                .unwrap_or(self.schema.len());
            if width != 0 && self.columns.len() != width {
                return Err(Error::new(
                    ERR_VIEW_WRONG_LIST,
                    "In definition of view, derived table or common table expression, SELECT list and column names list have different column counts",
                ));
            }
            // Remap output names; recursive working set may keep seed names when
            // a same-name nested WITH shadowed the CTE (TiDB errno 1054).
            if !self.shadow_same_name {
                self.schema = self.columns.clone();
            }
        }
        // TiDB/MySQL: derived-table / CTE output names must be unique (errno 1060),
        // including after `SELECT *` expands join schemas with overlapping names.
        check_duplicate_field_names(&self.schema)?;
        if !self.recursive.is_empty() {
            // TiDB: same-name nested WITH keeps recursive names as seed output;
            // outer col_name_list refs in the recursive arm → errno 1054.
            if self.shadow_same_name {
                for (_, rec) in &self.recursive {
                    if let Some(bad) =
                        unknown_outer_col_in_recursive(rec, &self.schema, &self.columns)
                    {
                        let _ = self.seed.close();
                        return Err(Error::new(
                            ERR_BAD_FIELD,
                            format!("Unknown column '{bad}' in 'where clause'"),
                        ));
                    }
                }
            }
            self.rows = iterate_recursive(
                &self.name,
                self.schema.clone(),
                std::mem::take(&mut self.rows),
                &self.recursive,
                &self.domain,
                &self.current_db,
                &self.txn,
                &self.runner,
                self.limit,
                self.offset,
            )?;
        } else if self.limit.is_some() || self.offset.is_some() {
            self.rows = apply_cte_limit(std::mem::take(&mut self.rows), self.limit, self.offset);
        }
        if !self.columns.is_empty() {
            self.schema = self.columns.clone();
        }
        // Always publish for sibling refs (mutual recursion). `share` only
        // gates reuse on a later open of the same CTE name.
        store_shared_cte(&self.name, self.schema.clone(), self.rows.clone());
        Ok(())
    }

    fn next(&mut self) -> Result<Option<Chunk>> {
        if self.emitted {
            return Ok(None);
        }
        self.emitted = true;
        let mut chunk = Chunk::new(self.schema.len(), self.rows.len());
        for row in self.rows.drain(..) {
            chunk.append_row(row);
        }
        Ok(Some(chunk))
    }

    fn close(&mut self) -> Result<()> {
        if self.from_cache {
            Ok(())
        } else {
            self.seed.close()
        }
    }

    fn schema(&self) -> &[String] {
        &self.schema
    }
}

/// Expand the recursive UNION / UNION ALL arm against the working set until
/// a step produces no new rows or the recursion depth limit is hit.
#[allow(clippy::too_many_arguments)]
fn iterate_recursive(
    name: &str,
    schema: Vec<String>,
    seed: Vec<Vec<Datum>>,
    arms: &[(SetOprType, SelectStmt)],
    domain: &Arc<Domain>,
    current_db: &str,
    txn: &Arc<TxnHandle>,
    runner: &CteRunner,
    limit: Option<u64>,
    offset: Option<u64>,
) -> Result<Vec<Vec<Datum>>> {
    // TiDB rejects ORDER BY / LIMIT / DISTINCT in the recursive arm.
    for (_, rec) in arms {
        if rec.limit.is_some() || !rec.order_by.is_empty() || rec.distinct {
            return Err(Error::new(
                ERR_UNSUPPORTED,
                "This version of TiDB doesn't yet support 'ORDER BY / LIMIT / SELECT DISTINCT in recursive query block of Common Table Expression'",
            ));
        }
        // TiDB `ErrCTERecursiveForbiddenOperator`: the recursive block cannot
        // aggregate or use window functions (`sum(n) … group by n`,
        // `row_number() over (…)`).
        if !rec.group_by.is_empty()
            || rec.fields.iter().any(|f| expr_has_agg_or_window(&f.expr))
            || rec.having.as_ref().is_some_and(expr_has_agg_or_window)
        {
            return Err(Error::new(
                ERR_CTE_RECURSIVE_FORBIDDEN_OPERATOR,
                format!(
                    "Recursive Common Table Expression '{name}' can contain neither aggregation nor window functions in recursive query block"
                ),
            ));
        }
        check_recursive_refs(rec, name)?;
    }
    let distinct = arms[0].0.is_distinct();
    // UNION (distinct) also collapses duplicate seed rows (TiDB / MySQL).
    let (mut all, _seen) = if distinct {
        let mut uniq = Vec::new();
        let mut seen = HashSet::new();
        for row in seed {
            if seen.insert(row_key(&row)) {
                uniq.push(row);
            }
        }
        (uniq, seen)
    } else {
        let seen: HashSet<Vec<String>> = seed.iter().map(|row| row_key(row)).collect();
        (seed, seen)
    };
    // Outer CTE LIMIT applies to the whole result (seed + recursive). TiDB
    // `computeSeedPart` stops reading the seed once it reaches limit + offset
    // rows, so a `limit 0` body never runs the recursive part at all.
    let limit_end = limit.map(|lim| lim.saturating_add(offset.unwrap_or(0)) as usize);
    if let Some(end) = limit_end {
        all.truncate(end);
    }
    let mut seen: HashSet<Vec<String>> = all.iter().map(|row| row_key(row)).collect();
    let limit_done = |rows: &Vec<Vec<Datum>>| limit_end.is_some_and(|end| rows.len() >= end);
    let mut working = all.clone();
    if working.is_empty() {
        return Ok(apply_cte_limit(all, limit, offset));
    }
    // TiDB/MySQL: a recursive arm that never reads this CTE runs once (the
    // planner turns it into a regular child and no depth limit applies).
    let self_ref = arms.iter().any(|(_, rec)| select_refs_table(rec, name));
    // TiDB counts the seed as iteration 1 (`computeSeedPart` sets curIter=1) and
    // rejects starting an iteration whose number exceeds @@cte_max_recursion_depth.
    // The depth check runs before `limitDone` (`computeRecursivePart`).
    let max_depth = if self_ref {
        cte_max_recursion_depth()
    } else {
        i64::MAX
    };
    let mut cur_iter: i64 = 1;
    if cur_iter > max_depth {
        return Err(cte_max_depth_error(cur_iter));
    }
    if limit_done(&all) {
        return Ok(apply_cte_limit(all, limit, offset));
    }
    loop {
        let mut step = Vec::new();
        for (arm_op, rec) in arms {
            let next = with_working_cte(name, schema.clone(), working.clone(), || {
                run_select(
                    rec,
                    domain,
                    current_db,
                    txn,
                    runner,
                    Some((name, working.len() as f64)),
                )
            })?;
            if let Some(row) = next.rows.first()
                && row.len() != schema.len()
            {
                return Err(Error::new(
                    ERR_WRONG_NUMBER_OF_COLUMNS_IN_SELECT,
                    "The used SELECT statements have a different number of columns",
                ));
            }
            // `UNION` between recursive arms dedupes those arms' rows.
            let dedupe = distinct || arm_op.is_distinct();
            for row in next.rows {
                if dedupe && !seen.insert(row_key(&row)) {
                    continue;
                }
                step.push(row);
            }
        }
        if step.is_empty() {
            // No rows this round: stop once the outer LIMIT is satisfied, or when
            // the working set is exhausted (TiDB `setupTblsForNewIteration`).
            break;
        }
        all.extend(step.clone());
        if limit_done(&all) {
            return Ok(apply_cte_limit(all, limit, offset));
        }
        if !self_ref {
            break;
        }
        working = step;
        cur_iter += 1;
        if cur_iter > max_depth {
            return Err(cte_max_depth_error(cur_iter));
        }
    }
    Ok(apply_cte_limit(all, limit, offset))
}

fn cte_max_depth_error(iter: i64) -> Error {
    Error::new(
        ERR_CTE_MAX_RECURSION_DEPTH,
        format!(
            "Recursive query aborted after {iter} iterations. Try increasing @@cte_max_recursion_depth to a larger value"
        ),
    )
}

fn apply_cte_limit(
    mut rows: Vec<Vec<Datum>>,
    limit: Option<u64>,
    offset: Option<u64>,
) -> Vec<Vec<Datum>> {
    let off = offset.unwrap_or(0) as usize;
    if off > 0 {
        if off >= rows.len() {
            return Vec::new();
        }
        rows = rows.split_off(off);
    }
    if let Some(lim) = limit {
        let n = lim as usize;
        if rows.len() > n {
            rows.truncate(n);
        }
    }
    rows
}

fn select_refs_table(select: &SelectStmt, name: &str) -> bool {
    select
        .join_tables()
        .into_iter()
        .any(|t| t.resolve_name().eq_ignore_ascii_case(name))
}

/// TiDB `checkRecursiveCTE` (3577): the recursive part may reference the CTE
/// table exactly once, at the top level of the query block. The planner runs
/// the same check when it picks up the arm (`WithClause::recursive_arm`); this
/// keeps the executor honest for arms built without that path.
fn check_recursive_refs(select: &SelectStmt, name: &str) -> Result<()> {
    if select
        .join_tables()
        .iter()
        .filter(|t| t.schema.is_none() && t.resolve_name().eq_ignore_ascii_case(name))
        .count()
        > 1
    {
        return Err(Error::new(
            ERR_INVALID_REQUIRES_SINGLE_REFERENCE,
            format!(
                "In recursive query block of Recursive Common Table Expression '{name}', the recursive table must be referenced only once, and not in any subquery"
            ),
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_select(
    select: &SelectStmt,
    domain: &Arc<Domain>,
    current_db: &str,
    txn: &Arc<TxnHandle>,
    runner: &CteRunner,
    recursive_scope: Option<(&str, f64)>,
) -> Result<QueryResult> {
    let stmt = Statement::Select(select.clone());
    run_statement(&stmt, domain, current_db, txn, runner, recursive_scope)
}

/// Run a subquery `ResultSetNode` (SELECT or set operation) to completion.
pub fn run_result_set(
    query: &ResultSetNode,
    domain: &Arc<Domain>,
    current_db: &str,
    txn: &Arc<TxnHandle>,
    runner: &CteRunner,
) -> Result<QueryResult> {
    let stmt = match query {
        ResultSetNode::Select(select) => Statement::Select(select.clone()),
        ResultSetNode::SetOpr(set) => Statement::SetOpr(set.clone()),
    };
    run_statement(&stmt, domain, current_db, txn, runner, None)
}

fn run_statement(
    stmt: &Statement,
    domain: &Arc<Domain>,
    current_db: &str,
    txn: &Arc<TxnHandle>,
    runner: &CteRunner,
    recursive_scope: Option<(&str, f64)>,
) -> Result<QueryResult> {
    runner(stmt, domain, current_db, txn, recursive_scope)
}

/// Materialize uncorrelated subqueries in a DML predicate.
///
/// `UPDATE`/`DELETE` filters are evaluated row-by-row, which cannot execute a
/// subquery (TiDB builds an Apply). Before filtering we run each uncorrelated
/// `IN`/`EXISTS`/scalar subquery once and rewrite it into a row-local form.
/// Correlated subqueries (unknown outer column) are left untouched.
pub fn pre_evaluate_dml_predicate(
    expr: &ExprNode,
    domain: &Arc<Domain>,
    current_db: &str,
    txn: &Arc<TxnHandle>,
    runner: &CteRunner,
) -> Result<ExprNode> {
    match expr {
        ExprNode::Binary(b) => {
            let mut b = b.clone();
            b.left = Box::new(pre_evaluate_dml_predicate(
                &b.left, domain, current_db, txn, runner,
            )?);
            b.right = Box::new(pre_evaluate_dml_predicate(
                &b.right, domain, current_db, txn, runner,
            )?);
            Ok(ExprNode::Binary(b))
        }
        ExprNode::Unary(u) => {
            let mut u = u.clone();
            u.expr = Box::new(pre_evaluate_dml_predicate(
                &u.expr, domain, current_db, txn, runner,
            )?);
            Ok(ExprNode::Unary(u))
        }
        ExprNode::InSubquery(i) => {
            let result = match run_result_set(&i.query, domain, current_db, txn, runner) {
                Ok(result) => result,
                // Unknown outer column: correlated, leave for the Apply path.
                Err(e) if e.code == ERR_BAD_FIELD => return Ok(expr.clone()),
                Err(e) => return Err(e),
            };
            // Row operands (`(SELECT a, b …) = ANY (SELECT …)` or `(a, b) IN
            // (SELECT x, y …)`) cannot be represented as an `IN` list of
            // scalars: evaluate the 3-valued row comparison to a constant.
            if matches!(&*i.expr, ExprNode::ScalarSubquery(_) | ExprNode::Row(_))
                || result.rows.iter().any(|row| row.len() > 1)
            {
                let left_values =
                    match pre_eval_row_operand(&i.expr, domain, current_db, txn, runner)? {
                        Some(values) => values,
                        None => return Ok(expr.clone()),
                    };
                let mut saw_null = false;
                for row in &result.rows {
                    let mut mismatch = false;
                    let mut row_null = false;
                    for (k, left) in left_values.iter().enumerate() {
                        let value = row.get(k).cloned().unwrap_or(Datum::Null);
                        if left.is_null() || value.is_null() {
                            row_null = true;
                            continue;
                        }
                        if !left.compare(&value).is_eq() {
                            mismatch = true;
                            break;
                        }
                    }
                    if mismatch {
                        continue;
                    }
                    if !row_null {
                        return Ok(ExprNode::Value(ValueExpr {
                            datum: Datum::I64(i64::from(!i.not)),
                        }));
                    }
                    saw_null = true;
                }
                let datum = if saw_null {
                    Datum::Null
                } else {
                    Datum::I64(i64::from(i.not))
                };
                return Ok(ExprNode::Value(ValueExpr { datum }));
            }
            let list = result
                .rows
                .into_iter()
                .map(|mut row| {
                    ExprNode::Value(ValueExpr {
                        datum: if row.is_empty() {
                            Datum::Null
                        } else {
                            row.swap_remove(0)
                        },
                    })
                })
                .collect();
            Ok(ExprNode::InList(InListExpr {
                expr: i.expr.clone(),
                not: i.not,
                list,
            }))
        }
        ExprNode::Exists(e) => {
            let result = match run_result_set(&e.query, domain, current_db, txn, runner) {
                Ok(result) => result,
                Err(e) if e.code == ERR_BAD_FIELD => return Ok(expr.clone()),
                Err(e) => return Err(e),
            };
            let found = !result.rows.is_empty();
            let datum = Datum::I64(i64::from(found != e.not));
            Ok(ExprNode::Value(ValueExpr { datum }))
        }
        // Nested subqueries (`DELETE ... WHERE f(col, (SELECT ...))`): recurse
        // into compound expressions so inner scalar/IN/EXISTS are pre-evaluated.
        ExprNode::Func(f) => {
            let mut f = f.clone();
            f.args = f
                .args
                .iter()
                .map(|arg| pre_evaluate_dml_predicate(arg, domain, current_db, txn, runner))
                .collect::<Result<Vec<_>>>()?;
            Ok(ExprNode::Func(f))
        }
        ExprNode::Cast(c) => {
            let mut c = c.clone();
            c.expr = Box::new(pre_evaluate_dml_predicate(
                &c.expr, domain, current_db, txn, runner,
            )?);
            Ok(ExprNode::Cast(c))
        }
        ExprNode::InList(l) => {
            let mut l = l.clone();
            l.expr = Box::new(pre_evaluate_dml_predicate(
                &l.expr, domain, current_db, txn, runner,
            )?);
            l.list = l
                .list
                .iter()
                .map(|item| pre_evaluate_dml_predicate(item, domain, current_db, txn, runner))
                .collect::<Result<Vec<_>>>()?;
            Ok(ExprNode::InList(l))
        }
        ExprNode::Between(b) => {
            let mut b = b.clone();
            b.expr = Box::new(pre_evaluate_dml_predicate(
                &b.expr, domain, current_db, txn, runner,
            )?);
            b.low = Box::new(pre_evaluate_dml_predicate(
                &b.low, domain, current_db, txn, runner,
            )?);
            b.high = Box::new(pre_evaluate_dml_predicate(
                &b.high, domain, current_db, txn, runner,
            )?);
            Ok(ExprNode::Between(b))
        }
        ExprNode::Like(l) => {
            let mut l = l.clone();
            l.expr = Box::new(pre_evaluate_dml_predicate(
                &l.expr, domain, current_db, txn, runner,
            )?);
            l.pattern = Box::new(pre_evaluate_dml_predicate(
                &l.pattern, domain, current_db, txn, runner,
            )?);
            Ok(ExprNode::Like(l))
        }
        ExprNode::IsNull(i) => {
            let mut i = i.clone();
            i.expr = Box::new(pre_evaluate_dml_predicate(
                &i.expr, domain, current_db, txn, runner,
            )?);
            Ok(ExprNode::IsNull(i))
        }
        ExprNode::Case(c) => {
            let mut c = c.clone();
            if let Some(operand) = &c.operand {
                c.operand = Some(Box::new(pre_evaluate_dml_predicate(
                    operand, domain, current_db, txn, runner,
                )?));
            }
            c.when_then = c
                .when_then
                .iter()
                .map(|(when, then)| {
                    Ok((
                        pre_evaluate_dml_predicate(when, domain, current_db, txn, runner)?,
                        pre_evaluate_dml_predicate(then, domain, current_db, txn, runner)?,
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            if let Some(else_expr) = &c.else_expr {
                c.else_expr = Some(Box::new(pre_evaluate_dml_predicate(
                    else_expr, domain, current_db, txn, runner,
                )?));
            }
            Ok(ExprNode::Case(c))
        }
        ExprNode::ScalarSubquery(s) => {
            let result = match run_result_set(&s.query, domain, current_db, txn, runner) {
                Ok(result) => result,
                Err(e) if e.code == ERR_BAD_FIELD => return Ok(expr.clone()),
                Err(e) => return Err(e),
            };
            if result.rows.len() > 1 {
                return Err(Error::new(
                    ERR_SUBQUERY_NO_1_ROW,
                    "Subquery returns more than 1 row",
                ));
            }
            let datum = result
                .rows
                .into_iter()
                .next()
                .and_then(|mut row| {
                    if row.is_empty() {
                        None
                    } else {
                        Some(row.swap_remove(0))
                    }
                })
                .unwrap_or(Datum::Null);
            Ok(ExprNode::Value(ValueExpr { datum }))
        }
        _ => Ok(expr.clone()),
    }
}

/// Pre-evaluate the left operand of a row-valued `IN`/`ANY`/`ALL` subquery:
/// `None` when it references an outer column (correlated, leave for Apply).
fn pre_eval_row_operand(
    expr: &ExprNode,
    domain: &Arc<Domain>,
    current_db: &str,
    txn: &Arc<TxnHandle>,
    runner: &CteRunner,
) -> Result<Option<Vec<Datum>>> {
    match expr {
        ExprNode::ScalarSubquery(s) => {
            let result = match run_result_set(&s.query, domain, current_db, txn, runner) {
                Ok(result) => result,
                Err(e) if e.code == ERR_BAD_FIELD => return Ok(None),
                Err(e) => return Err(e),
            };
            if result.rows.len() > 1 {
                return Err(Error::new(
                    ERR_SUBQUERY_NO_1_ROW,
                    "Subquery returns more than 1 row",
                ));
            }
            Ok(Some(
                result
                    .rows
                    .into_iter()
                    .next()
                    .filter(|row| !row.is_empty())
                    .unwrap_or_else(|| vec![Datum::Null]),
            ))
        }
        ExprNode::Row(row) => {
            let mut values = Vec::with_capacity(row.exprs.len());
            for item in &row.exprs {
                let evaluated = pre_evaluate_dml_predicate(item, domain, current_db, txn, runner)?;
                let value = match sealdb_expression::eval_expr(&evaluated) {
                    Ok(value) => value,
                    Err(e) if e.code == ERR_BAD_FIELD => return Ok(None),
                    Err(e) => return Err(e),
                };
                values.push(value);
            }
            Ok(Some(values))
        }
        other => {
            let evaluated = pre_evaluate_dml_predicate(other, domain, current_db, txn, runner)?;
            let value = match sealdb_expression::eval_expr(&evaluated) {
                Ok(value) => value,
                Err(e) if e.code == ERR_BAD_FIELD => return Ok(None),
                Err(e) => return Err(e),
            };
            Ok(Some(vec![value]))
        }
    }
}

fn collect_rows(exec: &mut Box<dyn Executor>) -> Result<Vec<Vec<Datum>>> {
    let mut rows = Vec::new();
    while let Some(chunk) = exec.next()? {
        for i in 0..chunk.num_rows() {
            rows.push(chunk.get_row(i));
        }
    }
    Ok(rows)
}

fn row_key(row: &[Datum]) -> Vec<String> {
    row.iter().map(Datum::display).collect()
}

/// First outer `col_name_list` name referenced by the recursive arm that is not
/// present in the seed output schema (TiDB same-name nested WITH shadowing).
fn unknown_outer_col_in_recursive(
    rec: &SelectStmt,
    seed_schema: &[String],
    outer_cols: &[String],
) -> Option<String> {
    if outer_cols.is_empty() {
        return None;
    }
    let mut found = None;
    let mut visit = |col: &ColumnNameExpr| {
        if found.is_some() {
            return;
        }
        let is_outer = outer_cols.iter().any(|c| c.eq_ignore_ascii_case(&col.name));
        if !is_outer {
            return;
        }
        let in_seed = seed_schema.iter().any(|s| {
            let bare = s.rsplit('.').next().unwrap_or(s.as_str());
            bare.eq_ignore_ascii_case(&col.name) || s.eq_ignore_ascii_case(&col.name)
        });
        if !in_seed {
            found = Some(col.name.clone());
        }
    };
    if let Some(sel) = &rec.selection {
        walk_expr_columns(sel, &mut visit);
    }
    for field in &rec.fields {
        walk_expr_columns(&field.expr, &mut visit);
    }
    found
}

/// Aggregate function names (`aggregation.GetAggFunc`) that TiDB rejects in a
/// recursive CTE block.
fn is_aggregate_name(name: &str) -> bool {
    matches!(
        name.to_ascii_uppercase().as_str(),
        "COUNT"
            | "SUM"
            | "AVG"
            | "MIN"
            | "MAX"
            | "GROUP_CONCAT"
            | "BIT_AND"
            | "BIT_OR"
            | "BIT_XOR"
            | "STD"
            | "STDDEV"
            | "STDDEV_POP"
            | "STDDEV_SAMP"
            | "VARIANCE"
            | "VAR_POP"
            | "VAR_SAMP"
            | "JSON_ARRAYAGG"
            | "JSON_OBJECTAGG"
            | "APPROX_COUNT_DISTINCT"
            | "ANY_VALUE"
            | "APPROX_PERCENTILE"
    )
}

/// Whether `expr` contains an aggregation or a window function.
fn expr_has_agg_or_window(expr: &ExprNode) -> bool {
    match expr {
        ExprNode::Window(_) => true,
        ExprNode::Func(f) => {
            is_aggregate_name(&f.name) || f.args.iter().any(expr_has_agg_or_window)
        }
        ExprNode::Binary(b) => expr_has_agg_or_window(&b.left) || expr_has_agg_or_window(&b.right),
        ExprNode::Unary(u) => expr_has_agg_or_window(&u.expr),
        ExprNode::Cast(c) => expr_has_agg_or_window(&c.expr),
        ExprNode::InList(i) => {
            expr_has_agg_or_window(&i.expr) || i.list.iter().any(expr_has_agg_or_window)
        }
        ExprNode::Between(b) => {
            expr_has_agg_or_window(&b.expr)
                || expr_has_agg_or_window(&b.low)
                || expr_has_agg_or_window(&b.high)
        }
        ExprNode::Like(l) => expr_has_agg_or_window(&l.expr) || expr_has_agg_or_window(&l.pattern),
        ExprNode::IsNull(i) => expr_has_agg_or_window(&i.expr),
        ExprNode::Case(c) => {
            c.operand
                .as_ref()
                .is_some_and(|e| expr_has_agg_or_window(e))
                || c.when_then
                    .iter()
                    .any(|(w, t)| expr_has_agg_or_window(w) || expr_has_agg_or_window(t))
                || c.else_expr
                    .as_ref()
                    .is_some_and(|e| expr_has_agg_or_window(e))
        }
        ExprNode::Row(r) => r.exprs.iter().any(expr_has_agg_or_window),
        ExprNode::Exists(_)
        | ExprNode::InSubquery(_)
        | ExprNode::ScalarSubquery(_)
        | ExprNode::QuantifiedCmp(_)
        | ExprNode::Column(_)
        | ExprNode::Value(_) => false,
    }
}

fn walk_expr_columns(expr: &ExprNode, visit: &mut impl FnMut(&ColumnNameExpr)) {
    match expr {
        ExprNode::Column(c) => visit(c),
        ExprNode::Binary(b) => {
            walk_expr_columns(&b.left, visit);
            walk_expr_columns(&b.right, visit);
        }
        ExprNode::Unary(u) => walk_expr_columns(&u.expr, visit),
        ExprNode::Func(f) => {
            for arg in &f.args {
                walk_expr_columns(arg, visit);
            }
        }
        ExprNode::Cast(c) => walk_expr_columns(&c.expr, visit),
        ExprNode::InList(i) => {
            walk_expr_columns(&i.expr, visit);
            for e in &i.list {
                walk_expr_columns(e, visit);
            }
        }
        ExprNode::Between(b) => {
            walk_expr_columns(&b.expr, visit);
            walk_expr_columns(&b.low, visit);
            walk_expr_columns(&b.high, visit);
        }
        ExprNode::Like(l) => {
            walk_expr_columns(&l.expr, visit);
            walk_expr_columns(&l.pattern, visit);
        }
        ExprNode::IsNull(i) => walk_expr_columns(&i.expr, visit),
        ExprNode::Case(c) => {
            if let Some(operand) = &c.operand {
                walk_expr_columns(operand, visit);
            }
            for (when, then) in &c.when_then {
                walk_expr_columns(when, visit);
                walk_expr_columns(then, visit);
            }
            if let Some(branch) = &c.else_expr {
                walk_expr_columns(branch, visit);
            }
        }
        ExprNode::Row(r) => {
            for expr in &r.exprs {
                walk_expr_columns(expr, visit);
            }
        }
        ExprNode::Value(_)
        | ExprNode::Exists(_)
        | ExprNode::InSubquery(_)
        | ExprNode::ScalarSubquery(_)
        | ExprNode::QuantifiedCmp(_)
        | ExprNode::Window(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::exec::VecExec;
    use sealdb_kv::Storage;
    use sealdb_parser::Parser;
    use std::sync::Mutex;

    #[test]
    fn test_cte_exec_uses_injected_runner_and_recursive_scope() {
        let stmt = Parser::new()
            .parse_one_stmt("WITH RECURSIVE c AS (SELECT 1 UNION SELECT * FROM c) SELECT * FROM c")
            .unwrap();
        let select = stmt.as_select().cloned().unwrap();
        let with = select.with.expect("with clause");
        let cte = with.find("c").expect("cte c").clone();
        let mut recursive = cte.recursive.clone().into_iter().collect::<Vec<_>>();
        recursive.extend(cte.recursive_rest.clone());
        assert!(!recursive.is_empty(), "parsed recursive arm");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let calls_for_runner = Arc::clone(&calls);
        let runner: CteRunner = Arc::new(move |_stmt, _domain, _db, _txn, scope| {
            calls_for_runner
                .lock()
                .unwrap()
                .push(scope.map(|(name, rows)| (name.to_string(), rows)));
            Ok(QueryResult {
                columns: vec!["a".to_string()],
                rows: vec![vec![Datum::I64(2)]],
                warnings: Vec::new(),
                affected_rows: 0,
                info: String::new(),
            })
        });
        let domain = Arc::new(Domain::new());
        let txn = Arc::new(TxnHandle::new(domain.begin().unwrap()));
        let seed = VecExec::new(vec!["a".to_string()], vec![vec![Datum::I64(1)]]);
        let mut exec = CTEExec::new(
            cte.col_name_list.clone(),
            "c".to_string(),
            recursive,
            Box::new(seed),
            domain,
            "test",
            txn,
            runner,
            false,
            false,
            None,
            None,
        );
        exec.open().unwrap();
        let mut rows = Vec::new();
        while let Some(chunk) = exec.next().unwrap() {
            for i in 0..chunk.num_rows() {
                rows.push(chunk.get_row(i));
            }
        }
        assert_eq!(rows, vec![vec![Datum::I64(1)], vec![Datum::I64(2)]]);
        let recorded = calls.lock().unwrap().clone();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0], Some(("c".to_string(), 1.0)));
        assert_eq!(recorded[1], Some(("c".to_string(), 1.0)));
    }
}
