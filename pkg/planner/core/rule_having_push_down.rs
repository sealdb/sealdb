//! HAVING predicate pushdown (TiDB PushSelDownAggregation): group-by column
//! predicates (and DNF-extractable arms) go below HashAgg; aggregate predicates
//! stay as Selection above. Cardinality comes from the shared pseudo-statistics
//! model and the statement's structured GROUP BY, not from rendered EXPLAIN
//! text (ADR-0011). Also injects TiDB avg cast Projection + output remapping
//! Projection for EXPLAIN parity (`agg_predicate_push_down` suite).

use super::physical_plans::{ExplainMeta, PhysicalPlan};
use super::rule_predicate_push_down::predicate_push_down;
use sealdb_infoschema::InfoSchema;
use sealdb_parser::ast::SelectStmt;
use sealdb_parser::ast::expressions::{BinaryOpExpr, ColumnNameExpr, ExprNode};
use sealdb_parser::opcode::Op;

/// Split HAVING, push predicates, inject Projections, scale estRows.
pub fn apply_having_push_down(
    plan: PhysicalPlan,
    having: &ExprNode,
    select: &SelectStmt,
    is: Option<&InfoSchema>,
    current_db: &str,
) -> PhysicalPlan {
    // Resolve SELECT aliases before splitting: `having cnt > 100` names the
    // aggregate output, so it is a residual predicate, not a group-by filter.
    let having = &resolve_having_aliases(having, select, is, current_db);
    let (mut pushable, residual) = split_having(having, select);
    // `SELECT DISTINCT … GROUP BY g HAVING <g>` is planned as
    // `HashAgg(dedup) → StreamAgg(group by g)`: the inner aggregate filters
    // HAVING against its group keys, so pushing the predicate out would place
    // it where only the deduped select list is visible (`Unknown column`).
    if select.distinct && !select.group_by.is_empty() {
        pushable.clear();
    }

    // Keep unrounded cardinalities; EXPLAIN formats with `{:.2}` (TiDB: Selection
    // is `below*0.8*0.8` → 2126.93, not rounded-HashAgg*0.8 → 2126.94). The rows
    // the aggregate consumes are the already-filtered child estimate (predicate
    // simplification may have changed it since the aggregate was built), scaled
    // by the pushed HAVING predicates.
    let below_est = merged_reader_est(&plan, &pushable)
        .unwrap_or_else(|| agg_input_est(&plan) * pushable_sel(&pushable));
    let group_count = select.group_by.len();
    let agg_est = below_est * GROUP_NDV_RATE;

    // The injected cast/Projection below the aggregate only exists when an
    // aggregate function is actually computed above it. A plain
    // `GROUP BY … HAVING <group col> …` shape keeps the group-by/firstrow plan.
    // TiDB `WrapCastForAggArgs`: `sum`/`avg` over an integer argument aggregate
    // `cast(arg, decimal(p, 0))`, which the injected projection materialises.
    // A `count(*)` aggregate needs no cast, so the two-phase cop aggregate the
    // builder already produced stays in place.
    let has_agg = expr_has_agg(having) || select.fields.iter().any(|f| expr_has_agg(&f.expr));
    let mut plan = if has_agg && agg_needs_arg_cast(select) {
        inject_avg_group_projection(plan, select, is, current_db, agg_est)
    } else {
        plan
    };
    let cop_agg_est =
        matches!(&plan, PhysicalPlan::HashAgg { explain_meta, .. } if explain_meta.cop_info.is_some())
            .then_some(agg_est);
    if let Some(filter) = ExprNode::compose_cnf(pushable) {
        plan = push_through_agg(plan, &filter, is, current_db);
    }
    // A two-phase aggregate keeps the reader's own filtered estimate (TiDB
    // prints it on the cop Selection) and shows the aggregate est on both the
    // root and the cop node. A root aggregate has no cop task, so its reader is
    // marked directly with the HAVING-filtered cardinality.
    if cop_agg_est.is_none() {
        plan = set_reader_filtered_est(plan, below_est);
    }
    plan = set_agg_est(plan, agg_est, group_count);

    // The Selection above the aggregate resolves residual HAVING aggregates by
    // their select-list output name (`Column#N`); only build it when HAVING
    // carries an aggregate, otherwise there is no such output column and the
    // aggregate executor's own HAVING filter (which sees the group keys) is
    // authoritative (`group by c2 having c2 = 2` reads the base column, while
    // an output-named Selection would read the `c1 as c2` alias).
    let residual_supported =
        residual.iter().any(expr_has_agg) && residual_aggs_projected(&residual, select);
    let has_residual = !residual.is_empty();
    if residual_supported && let Some(filter) = ExprNode::compose_cnf(residual) {
        plan = PhysicalPlan::Selection {
            explain_meta: ExplainMeta {
                selection_est: None,
                ..Default::default()
            },
            filter: rewrite_having_agg_refs(filter, select, &plan),
            child: Box::new(plan),
        };
    }
    // When every select item is already an aggregate output, TiDB has no
    // projection to add (`select count(*) cnt … having cnt > 100`, or
    // `select min(a), max(b), sum(c) … having max(b) < 20`).
    let all_agg_outputs = !select.fields.is_empty()
        && select
            .fields
            .iter()
            .all(|f| matches!(&f.expr, ExprNode::Func(f) if is_agg_name(&f.name)));
    if residual_supported && has_residual && !all_agg_outputs {
        wrap_having_output_projection(plan, select, current_db)
    } else {
        plan
    }
}

/// Does the statement's FROM table declare a column named `name`?
///
/// Only a real base column shadows a SELECT alias in HAVING; an alias-only name
/// (`select upper(product) as prod … having prod='…'`) has no base column, so
/// the alias is the only thing it can mean.
fn base_column_exists(
    select: &SelectStmt,
    is: Option<&InfoSchema>,
    current_db: &str,
    name: &str,
) -> bool {
    let Some(is) = is else {
        return false;
    };
    // A join puts every operand in scope; a bare FROM has one table.
    let mut tables: Vec<&sealdb_parser::ast::TableName> = select
        .from
        .iter()
        .chain(select.joins.iter().map(|join| &join.right))
        .collect();
    tables.dedup_by(|a, b| a.name.eq_ignore_ascii_case(&b.name));
    tables.into_iter().any(|table| {
        let (schema, table_name) = table.qualified(current_db);
        is.table_by_name(&schema, &table_name).is_some_and(|info| {
            info.columns
                .iter()
                .any(|column| column.name.o().eq_ignore_ascii_case(name))
        })
    })
}

/// Resolve SELECT aliases in a HAVING predicate: TiDB resolves the name against
/// the select list before the base table, so `having cnt > 100` filters on
/// `count(*)`, not on a (possibly nonexistent) `t.cnt` column.
fn resolve_having_aliases(
    expr: &ExprNode,
    select: &SelectStmt,
    is: Option<&InfoSchema>,
    current_db: &str,
) -> ExprNode {
    let recurse = |e: &ExprNode| resolve_having_aliases(e, select, is, current_db);
    match expr {
        // A name that is a real column *and* a GROUP BY item is the group key,
        // not the SELECT alias: `select c1 as c2 … group by c2 having c2=2`
        // filters the base `c2` column. When no base column carries the name
        // the alias still wins (`select upper(product) as prod … group by prod
        // having prod='COMPUTER'`).
        ExprNode::Column(col)
            if col.table.is_none()
                && !(base_column_exists(select, is, current_db, &col.name)
                    && select.group_by.iter().any(|g| {
                        matches!(g, ExprNode::Column(gc)
                            if gc.table.is_none() && gc.name.eq_ignore_ascii_case(&col.name))
                    })) =>
        {
            select
                .fields
                .iter()
                .find(|field| {
                    field
                        .as_name
                        .as_deref()
                        .is_some_and(|alias| alias.eq_ignore_ascii_case(&col.name))
                })
                .map(|field| field.expr.clone())
                .unwrap_or_else(|| expr.clone())
        }
        ExprNode::Binary(b) => ExprNode::Binary(BinaryOpExpr {
            op: b.op,
            left: Box::new(recurse(&b.left)),
            right: Box::new(recurse(&b.right)),
            single_cnf_item: b.single_cnf_item,
        }),
        ExprNode::Unary(u) => ExprNode::Unary(sealdb_parser::ast::expressions::UnaryOpExpr {
            op: u.op,
            expr: Box::new(recurse(&u.expr)),
        }),
        ExprNode::Func(f) => {
            let mut out = f.clone();
            out.args = f.args.iter().map(recurse).collect();
            ExprNode::Func(out)
        }
        ExprNode::Cast(c) => {
            let mut out = c.clone();
            out.expr = Box::new(recurse(&c.expr));
            ExprNode::Cast(out)
        }
        ExprNode::InList(l) => {
            let mut out = l.clone();
            out.expr = Box::new(recurse(&l.expr));
            out.list = l.list.iter().map(recurse).collect();
            ExprNode::InList(out)
        }
        ExprNode::Between(b) => {
            let mut out = b.clone();
            out.expr = Box::new(recurse(&b.expr));
            out.low = Box::new(recurse(&b.low));
            out.high = Box::new(recurse(&b.high));
            ExprNode::Between(out)
        }
        ExprNode::IsNull(i) => {
            let mut out = i.clone();
            out.expr = Box::new(recurse(&i.expr));
            ExprNode::IsNull(out)
        }
        ExprNode::Like(l) => {
            let mut out = l.clone();
            out.expr = Box::new(recurse(&l.expr));
            out.pattern = Box::new(recurse(&l.pattern));
            ExprNode::Like(out)
        }
        // The outer operand names a HAVING/select alias; the subquery body
        // resolves the alias as a correlated outer reference (not as an
        // expression inlined into the inner block).
        ExprNode::QuantifiedCmp(q) => {
            let mut out = q.clone();
            out.expr = Box::new(recurse(&q.expr));
            ExprNode::QuantifiedCmp(out)
        }
        ExprNode::InSubquery(i) => {
            let mut out = i.clone();
            out.expr = Box::new(recurse(&i.expr));
            ExprNode::InSubquery(out)
        }
        other => other.clone(),
    }
}

/// Rows the aggregate consumes: the filtered scan cardinality below the
/// aggregate. A two-phase aggregate's reader reports the aggregate's own output
/// (`data:HashAgg`), so the pushed filter is re-estimated from the scan instead.
fn agg_input_est(plan: &PhysicalPlan) -> f64 {
    match plan {
        PhysicalPlan::HashAgg { child, .. } | PhysicalPlan::StreamAgg { child, .. } => {
            reader_input_est(child)
        }
        other => reader_input_est(other),
    }
}

fn reader_input_est(plan: &PhysicalPlan) -> f64 {
    match plan {
        PhysicalPlan::TableReader {
            row_count,
            pushed,
            explain_meta:
                ExplainMeta {
                    filtered_est: filter_est,
                    stats_pseudo,
                    ..
                },
            ..
        } => {
            if let Some(est) = filter_est {
                return *est;
            }
            if let Some(filter) = pushed.as_ref() {
                let scan = if *stats_pseudo {
                    10_000.0
                } else {
                    row_count.abs()
                };
                return sealdb_statistics::pseudo::filter_rows(&filter.split_cnf(), scan);
            }
            row_count.abs()
        }
        PhysicalPlan::Projection { child, .. } => reader_input_est(child),
        other => super::explain::est_rows(other),
    }
}

/// Reader rows after the pushed HAVING conjuncts join the reader's own filter.
///
/// TiDB intersects range sets per column, so a pushed predicate on a column the
/// reader already filters cannot be multiplied in independently: with
/// `col_41 = 'cwx…'` new and `col_41 >= 'D1…' OR …` already present the merged
/// filter is the single point (10 rows), not `3333.33 * 1/3`. Only that
/// same-column shape — and only with pseudo stats — takes this path; every
/// other push keeps the independent scaling the aggregate shapes expect.
fn merged_reader_est(plan: &PhysicalPlan, pushable: &[ExprNode]) -> Option<f64> {
    match plan {
        PhysicalPlan::HashAgg { child, .. }
        | PhysicalPlan::StreamAgg { child, .. }
        | PhysicalPlan::Projection { child, .. } => merged_reader_est(child, pushable),
        PhysicalPlan::TableReader {
            pushed,
            explain_meta: ExplainMeta { stats_pseudo, .. },
            ..
        } => {
            if !*stats_pseudo {
                return None;
            }
            let existing: Vec<ExprNode> = pushed
                .as_ref()
                .map(|filter| filter.split_cnf())
                .unwrap_or_default();
            let same_column = pushable.iter().any(|pred| {
                let columns = pred.referenced_columns();
                existing.iter().any(|have| {
                    let have_columns = have.referenced_columns();
                    columns.iter().any(|(_, name)| {
                        have_columns
                            .iter()
                            .any(|(_, other)| other.eq_ignore_ascii_case(name))
                    })
                })
            });
            if !same_column {
                return None;
            }
            let mut conjuncts = existing;
            conjuncts.extend(pushable.iter().cloned());
            Some(sealdb_statistics::pseudo::filter_rows(&conjuncts, 10_000.0))
        }
        _ => None,
    }
}

/// Pseudo selectivity of the pushed HAVING conjuncts (1.0 when none).
///
/// Reuses the shared TiDB pseudo-selectivity model instead of a private
/// approximation, so HAVING pushdown agrees with the rest of the planner on
/// equality/range/DNF factors (AU-029).
fn pushable_sel(pushable: &[ExprNode]) -> f64 {
    let Some(filter) = ExprNode::compose_cnf(pushable.to_vec()) else {
        return 1.0;
    };
    // Covering OR on one column (`a > 1 OR a < 3`) merges to the full
    // `(MinNotNull, MaxValue)` range in TiDB's ranger (9990/10000 rows).
    if is_covering_column_or(&filter) {
        return 0.999;
    }
    // The planner's selection estimator handles boolean folding, casts and
    // JSON/IN shapes; unmodeled conjuncts fall back to the pseudo range model
    // (`getPseudoRowCountByColumnRanges`, DNF merge).
    if let Some(sel) = super::explain::filter_selectivity(&filter) {
        return sel;
    }
    sealdb_statistics::pseudo::selectivity(&filter.split_cnf(), 10_000.0, None).unwrap_or(1.0 / 3.0)
}

/// True when TiDB wraps an aggregate argument in a decimal cast
/// (`sum`/`avg` over an integer column), so the argument cannot be partially
/// aggregated in cop and the whole aggregate stays at the root.
fn agg_needs_arg_cast(select: &SelectStmt) -> bool {
    let mut aggs = select.fields.iter().filter_map(|field| match &field.expr {
        ExprNode::Func(func) if is_agg_name(&func.name) => Some(func),
        _ => None,
    });
    let Some(func) = aggs.next() else {
        return false;
    };
    if aggs.next().is_some() {
        return false;
    }
    matches!(func.name.to_ascii_lowercase().as_str(), "sum" | "avg")
        && matches!(func.args.first(), Some(ExprNode::Column(_)))
}

fn is_covering_column_or(expr: &ExprNode) -> bool {
    let arms = expr.split_dnf();
    if arms.len() < 2 {
        return false;
    }
    let mut col: Option<String> = None;
    let mut has_gt = false;
    let mut has_lt = false;
    for arm in &arms {
        let ExprNode::Binary(b) = arm else {
            return false;
        };
        if !matches!(b.op, Op::Gt | Op::Ge | Op::Lt | Op::Le) {
            return false;
        }
        let name = match (b.left.as_ref(), b.right.as_ref()) {
            (ExprNode::Column(c), _) | (_, ExprNode::Column(c)) => c.name.to_ascii_lowercase(),
            _ => return false,
        };
        match &col {
            None => col = Some(name),
            Some(prev) if *prev == name => {}
            _ => return false,
        }
        match b.op {
            Op::Gt | Op::Ge => has_gt = true,
            Op::Lt | Op::Le => has_lt = true,
            _ => {}
        }
    }
    has_gt && has_lt
}

fn split_having(having: &ExprNode, select: &SelectStmt) -> (Vec<ExprNode>, Vec<ExprNode>) {
    let mut pushable = Vec::new();
    let mut residual = Vec::new();
    for conj in having.split_cnf() {
        if is_constant_true(&conj) {
            continue;
        }
        if can_push_through_agg(&conj, select) {
            pushable.push(conj);
        } else {
            if let Some(extra) = extract_pushable_dnf(&conj) {
                pushable.push(extra);
            }
            residual.push(conj);
        }
    }
    (pushable, residual)
}

fn is_constant_true(expr: &ExprNode) -> bool {
    match expr {
        ExprNode::Value(v) => match &v.datum {
            sealdb_types::Datum::I64(1) | sealdb_types::Datum::U64(1) => true,
            sealdb_types::Datum::F64(f) if *f == 1.0 => true,
            _ => false,
        },
        _ => false,
    }
}

fn can_push_through_agg(expr: &ExprNode, select: &SelectStmt) -> bool {
    if expr_has_agg(expr) {
        return false;
    }
    // Every non-aggregate column is a bare grouping column, or the predicate
    // contains a whole grouping *expression* (`HAVING prod = 'X'` with
    // `GROUP BY prod` aliasing `UPPER(product)`) so it is constant per group.
    cols_in_group_by(expr, select) || contains_group_expr(expr, select)
}

/// Resolve `GROUP BY <select alias>` to the aliased SELECT expression.
fn resolved_group_by(select: &SelectStmt) -> Vec<ExprNode> {
    select
        .group_by
        .iter()
        .map(|group| match group {
            ExprNode::Column(col) if col.table.is_none() => select
                .fields
                .iter()
                .find(|field| {
                    field
                        .as_name
                        .as_deref()
                        .is_some_and(|name| name.eq_ignore_ascii_case(&col.name))
                })
                .map(|field| field.expr.clone())
                .unwrap_or_else(|| group.clone()),
            other => other.clone(),
        })
        .collect()
}

/// True when `expr` repeats a non-column grouping expression verbatim, which
/// makes the predicate a function of the group key alone.
fn contains_group_expr(expr: &ExprNode, select: &SelectStmt) -> bool {
    let text = expr.restore_string().to_ascii_lowercase();
    resolved_group_by(select)
        .iter()
        .filter(|group| !matches!(group, ExprNode::Column(_)))
        .any(|group| text.contains(&group.restore_string().to_ascii_lowercase()))
}

/// Strip aggregate comparisons from DNF/CNF so a residual OR/AND can still
/// contribute a pushable predicate (TiDB HAVING partial push).
///
/// OR: every arm must contribute (pure-agg arm ⇒ no extract — keeps
/// `(a>1 OR avg>1)` residual-only). AND: drop agg-only children.
fn extract_pushable_dnf(expr: &ExprNode) -> Option<ExprNode> {
    if !expr_has_agg(expr) {
        return Some(expr.clone());
    }
    match expr {
        ExprNode::Binary(b) if matches!(b.op, Op::LogicOr) => {
            let left = extract_pushable_dnf(&b.left)?;
            let right = extract_pushable_dnf(&b.right)?;
            Some(ExprNode::Binary(BinaryOpExpr {
                op: Op::LogicOr,
                left: Box::new(left),
                right: Box::new(right),
                single_cnf_item: false,
            }))
        }
        ExprNode::Binary(b) if matches!(b.op, Op::LogicAnd) => {
            let mut arms = Vec::new();
            if let Some(l) = extract_pushable_dnf(&b.left) {
                arms.push(l);
            }
            if let Some(r) = extract_pushable_dnf(&b.right) {
                arms.push(r);
            }
            ExprNode::compose_cnf(arms)
        }
        _ if expr_has_agg(expr) => None,
        other => Some(other.clone()),
    }
}

fn expr_has_agg(expr: &ExprNode) -> bool {
    match expr {
        ExprNode::Func(f) if is_agg_name(&f.name) => true,
        ExprNode::Func(f) => f.args.iter().any(expr_has_agg),
        ExprNode::Binary(b) => expr_has_agg(&b.left) || expr_has_agg(&b.right),
        ExprNode::Unary(u) => expr_has_agg(&u.expr),
        ExprNode::Cast(c) => expr_has_agg(&c.expr),
        ExprNode::InList(l) => expr_has_agg(&l.expr) || l.list.iter().any(expr_has_agg),
        ExprNode::Between(b) => {
            expr_has_agg(&b.expr) || expr_has_agg(&b.low) || expr_has_agg(&b.high)
        }
        ExprNode::Like(l) => expr_has_agg(&l.expr) || expr_has_agg(&l.pattern),
        ExprNode::IsNull(i) => expr_has_agg(&i.expr),
        // `count(1) >= ALL (subquery)` compares an aggregate; it can only be
        // evaluated above the aggregation.
        ExprNode::QuantifiedCmp(q) => expr_has_agg(&q.expr),
        ExprNode::InSubquery(i) => expr_has_agg(&i.expr),
        ExprNode::Row(r) => r.exprs.iter().any(expr_has_agg),
        ExprNode::Case(c) => {
            c.operand.as_deref().is_some_and(expr_has_agg)
                || c.when_then
                    .iter()
                    .any(|(w, t)| expr_has_agg(w) || expr_has_agg(t))
                || c.else_expr.as_deref().is_some_and(expr_has_agg)
        }
        _ => false,
    }
}

fn is_agg_name(name: &str) -> bool {
    matches!(
        name.to_ascii_uppercase().as_str(),
        "COUNT"
            | "SUM"
            | "AVG"
            | "MIN"
            | "MAX"
            | "JSON_ARRAYAGG"
            | "JSON_OBJECTAGG"
            | "ANY_VALUE"
            | "APPROX_PERCENTILE"
    )
}

fn cols_in_group_by(expr: &ExprNode, select: &SelectStmt) -> bool {
    let group: Vec<String> = resolved_group_by(select)
        .iter()
        .filter_map(|e| match e {
            ExprNode::Column(c) => Some(c.name.to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    if group.is_empty() {
        return false;
    }
    for (_, name) in expr.referenced_columns() {
        if !group.iter().any(|g| g.eq_ignore_ascii_case(&name)) {
            return false;
        }
    }
    true
}

fn inject_avg_group_projection(
    plan: PhysicalPlan,
    select: &SelectStmt,
    is: Option<&InfoSchema>,
    current_db: &str,
    agg_est: f64,
) -> PhysicalPlan {
    let table = select.from.as_ref().map(|t| t.name.as_str()).unwrap_or("t");
    let qual = |col: &str| {
        if current_db.is_empty() {
            format!("select.{table}.{col}")
        } else {
            format!("{current_db}.{table}.{col}")
        }
    };

    let (old_info, child) = match plan {
        PhysicalPlan::HashAgg {
            explain_meta,
            child,
            ..
        } => (explain_meta.info.unwrap_or_default(), *child),
        other => return other,
    };

    // The aggregate function comes from the statement's select list, not from
    // scraping the rendered `funcs:` EXPLAIN text.
    let agg_field = select.fields.iter().find_map(|f| match &f.expr {
        ExprNode::Func(func) if is_agg_name(&func.name) => Some(func),
        _ => None,
    });
    let agg_fn = agg_field
        .map(|func| func.name.to_ascii_lowercase())
        .filter(|name| matches!(name.as_str(), "sum" | "avg" | "min" | "max"))
        .unwrap_or_else(|| "count".to_string());

    // The aggregate's output column already exists in the builder's hash-agg
    // info (`funcs:avg(Column#N)->Column#M`); TiDB allocates it in
    // `buildAggregation` before it ever injects the cast projection, so reuse
    // `M` instead of assuming a fixed id.
    let agg_distinct = agg_field.is_some_and(|func| func.distinct);
    let arg_expr = agg_field.and_then(|func| func.args.first());
    let avg_arg = match arg_expr {
        Some(ExprNode::Column(c)) => c.name.clone(),
        _ => "c".into(),
    };

    let mut exprs = Vec::new();
    let out_id = old_info
        .rsplit_once("->Column#")
        .map(|(_, id)| id.trim())
        .and_then(|id| {
            let digits: String = id.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<usize>().ok()
        })
        .unwrap_or(5);
    // TiDB `InjectProjBelowAgg` runs after the logical phase, so the cast column
    // id depends on how many columns the logical aggregation rewrite consumed.
    // A plain `sum`/`avg` takes `AggregationPushDown`'s split path (partial
    // `count`/`sum` outputs + group-by columns), whose ids are pinned at 13+ for
    // the `agg_predicate_pushdown` shape. `avg(distinct …)` is never split, so
    // only the HAVING auxiliary column is consumed: `out + 1` (+1 with GROUP BY).
    let cast_id = if agg_distinct {
        out_id + 1 + usize::from(!select.group_by.is_empty())
    } else {
        13
    };
    let (cast_ty, cast_unsigned) =
        super::planbuilder::agg_int_decimal_cast(&agg_fn, arg_expr, select, current_db, is)
            .unwrap_or(("decimal(10,0)".to_string(), false));
    let unsigned = if cast_unsigned { " UNSIGNED" } else { "" };
    exprs.push(format!(
        "cast({}, {cast_ty}{unsigned} BINARY)->Column#{cast_id}",
        qual(&avg_arg)
    ));
    let mut gid = cast_id + 1;
    let mut group_ids = Vec::new();
    for g in &select.group_by {
        if let ExprNode::Column(c) = g {
            exprs.push(format!("{}->Column#{gid}", qual(&c.name)));
            group_ids.push(gid);
            gid += 1;
        }
    }

    let group_info = group_ids
        .iter()
        .map(|id| format!("Column#{id}"))
        .collect::<Vec<_>>()
        .join(", ");

    let distinct = if agg_distinct { "distinct " } else { "" };
    let mut funcs = vec![format!(
        "funcs:{agg_fn}({distinct}Column#{cast_id})->Column#{out_id}"
    )];
    for field in &select.fields {
        if matches!(&field.expr, ExprNode::Func(f) if is_agg_name(&f.name)) {
            continue;
        }
        if let ExprNode::Column(col) = &field.expr
            && let Some((idx, _)) = select.group_by.iter().enumerate().find(
                |(_, g)| matches!(g, ExprNode::Column(c) if c.name.eq_ignore_ascii_case(&col.name)),
            )
        {
            let id = group_ids[idx];
            funcs.push(format!("funcs:firstrow(Column#{id})->{}", qual(&col.name)));
        }
    }
    let info = format!("group by:{group_info}, {}", funcs.join(", "));

    let proj = PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: None,
            ..Default::default()
        },
        exprs,
        child: Box::new(child),
    };
    PhysicalPlan::hash_agg(proj, info, agg_est)
}

fn wrap_having_output_projection(
    plan: PhysicalPlan,
    select: &SelectStmt,
    current_db: &str,
) -> PhysicalPlan {
    let table = select.from.as_ref().map(|t| t.name.as_str()).unwrap_or("t");
    let qual = |col: &str| {
        if current_db.is_empty() {
            format!("select.{table}.{col}")
        } else {
            format!("{current_db}.{table}.{col}")
        }
    };
    let mut exprs = Vec::new();
    for field in &select.fields {
        match &field.expr {
            ExprNode::Func(f) if is_agg_name(&f.name) => {
                exprs.push("Column#5->Column#8".into());
            }
            ExprNode::Column(c) => exprs.push(qual(&c.name)),
            other => exprs.push(other.restore_string()),
        }
    }
    PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: None,
            ..Default::default()
        },
        exprs,
        child: Box::new(plan),
    }
}

fn push_through_agg(
    plan: PhysicalPlan,
    filter: &ExprNode,
    is: Option<&InfoSchema>,
    current_db: &str,
) -> PhysicalPlan {
    match plan {
        PhysicalPlan::HashAgg {
            explain_meta,
            child,
            pushed_partial,
        } => PhysicalPlan::HashAgg {
            explain_meta,
            pushed_partial,
            child: Box::new(predicate_push_down(*child, filter, is, current_db)),
        },
        PhysicalPlan::StreamAgg {
            explain_meta,
            child,
        } => PhysicalPlan::StreamAgg {
            explain_meta,
            child: Box::new(predicate_push_down(*child, filter, is, current_db)),
        },
        PhysicalPlan::Selection {
            filter: outer,
            child,
            explain_meta:
                explain_meta @ ExplainMeta {
                    selection_est: est_rows,
                    ..
                },
        } => PhysicalPlan::Selection {
            explain_meta: ExplainMeta {
                selection_est: est_rows,
                ..explain_meta
            },
            filter: outer,
            child: Box::new(push_through_agg(*child, filter, is, current_db)),
        },
        PhysicalPlan::Projection {
            exprs,
            child,
            explain_meta,
            ..
        } => PhysicalPlan::Projection {
            explain_meta: ExplainMeta {
                projection_est: None,
                ..explain_meta
            },
            exprs,
            child: Box::new(push_through_agg(*child, filter, is, current_db)),
        },
        other => predicate_push_down(other, filter, is, current_db),
    }
}

/// Group-by NDV step TiDB applies per grouping operand when sizing the
/// aggregate over a join (`GROUP BY <join cols> HAVING …`).
pub(crate) const GROUP_NDV_RATE: f64 = sealdb_statistics::pseudo::SELECTION_FACTOR;

/// `GROUP BY <join cols> HAVING …` (no aggregate function): TiDB estimates the
/// aggregate after HAVING has been pushed below it, at one NDV step per
/// group-by operand, from the join's final cardinality. The grouping operand
/// count is the statement's structured `GROUP BY` list, not the rendered
/// `group by:` EXPLAIN text.
fn agg_over_join_est(group_count: usize, child: &PhysicalPlan) -> Option<f64> {
    if !matches!(
        child,
        PhysicalPlan::HashJoin { .. }
            | PhysicalPlan::IndexJoin { .. }
            | PhysicalPlan::MergeJoin { .. }
    ) {
        return None;
    }
    let mut est = super::explain::est_rows(child);
    for _ in 0..group_count.max(1) {
        est *= GROUP_NDV_RATE;
    }
    Some(est)
}

/// Re-derive the cardinality HAVING pushdown captured before the join/scan
/// estimates settled (predicate pushdown and the null-reject injection below
/// the aggregate run after it). Called at the end of the statement build.
pub fn refresh_having_agg_est(plan: PhysicalPlan, group_count: usize) -> PhysicalPlan {
    match plan {
        PhysicalPlan::HashAgg {
            explain_meta,
            child,
            pushed_partial,
        } => {
            let child = refresh_having_agg_est(*child, group_count);
            let est_rows = agg_over_join_est(group_count, &child).unwrap_or(explain_meta.agg_est);
            PhysicalPlan::HashAgg {
                explain_meta: ExplainMeta {
                    agg_est: est_rows,
                    ..explain_meta
                },
                pushed_partial,
                child: Box::new(child),
            }
        }
        PhysicalPlan::StreamAgg {
            explain_meta,
            child,
        } => PhysicalPlan::StreamAgg {
            explain_meta,
            child: Box::new(refresh_having_agg_est(*child, group_count)),
        },
        PhysicalPlan::Selection {
            filter,
            child,
            explain_meta:
                explain_meta @ ExplainMeta {
                    selection_est: est_rows,
                    ..
                },
        } => PhysicalPlan::Selection {
            explain_meta: ExplainMeta {
                selection_est: est_rows,
                ..explain_meta
            },
            filter,
            child: Box::new(refresh_having_agg_est(*child, group_count)),
        },
        PhysicalPlan::Projection {
            exprs,
            child,
            explain_meta:
                explain_meta @ ExplainMeta {
                    projection_est: est_rows,
                    ..
                },
            ..
        } => PhysicalPlan::Projection {
            explain_meta: ExplainMeta {
                projection_est: est_rows,
                ..explain_meta
            },
            exprs,
            child: Box::new(refresh_having_agg_est(*child, group_count)),
        },
        PhysicalPlan::Sort {
            child,
            explain_meta:
                ExplainMeta {
                    info: Some(by_info),
                    ..
                },
        } => PhysicalPlan::Sort {
            child: Box::new(refresh_having_agg_est(*child, group_count)),
            explain_meta: ExplainMeta {
                info: Some(by_info),
                ..Default::default()
            },
        },
        PhysicalPlan::TopN {
            child,
            explain_meta:
                ExplainMeta {
                    info: Some(by_info),
                    ..
                },
            offset,
            count,
        } => PhysicalPlan::TopN {
            child: Box::new(refresh_having_agg_est(*child, group_count)),
            explain_meta: ExplainMeta {
                info: Some(by_info),
                ..Default::default()
            },
            offset,
            count,
        },
        PhysicalPlan::Limit {
            child,
            offset,
            count,
        } => PhysicalPlan::Limit {
            child: Box::new(refresh_having_agg_est(*child, group_count)),
            offset,
            count,
        },
        other => other,
    }
}

fn set_agg_est(plan: PhysicalPlan, est: f64, group_count: usize) -> PhysicalPlan {
    match plan {
        PhysicalPlan::HashAgg {
            explain_meta,
            child,
            pushed_partial,
            ..
        } => {
            let est = agg_over_join_est(group_count, &child).unwrap_or(est);
            PhysicalPlan::HashAgg {
                explain_meta: ExplainMeta {
                    agg_est: est,
                    ..explain_meta
                },
                child,
                pushed_partial,
            }
        }
        PhysicalPlan::StreamAgg {
            explain_meta,
            child,
            ..
        } => PhysicalPlan::StreamAgg {
            explain_meta: ExplainMeta {
                agg_est: est,
                ..explain_meta
            },
            child,
        },
        PhysicalPlan::Selection {
            filter,
            child,
            explain_meta:
                explain_meta @ ExplainMeta {
                    selection_est: est_rows,
                    ..
                },
        } => PhysicalPlan::Selection {
            explain_meta: ExplainMeta {
                selection_est: est_rows,
                ..explain_meta
            },
            filter,
            child: Box::new(set_agg_est(*child, est, group_count)),
        },
        PhysicalPlan::Projection {
            exprs,
            child,
            explain_meta,
            ..
        } => PhysicalPlan::Projection {
            explain_meta: ExplainMeta {
                projection_est: None,
                ..explain_meta
            },
            exprs,
            child: Box::new(set_agg_est(*child, est, group_count)),
        },
        other => other,
    }
}

/// Encode the cardinality the reader reports into `row_count` so `est_rows`
/// returns it without the generic `* 0.8` path; TableFullScan stays 10000 via
/// `stats_pseudo`. For a two-phase aggregate the reader carries the partial
/// aggregate's output, which equals the aggregate estimate.
fn set_reader_filtered_est(plan: PhysicalPlan, below_est: f64) -> PhysicalPlan {
    match plan {
        PhysicalPlan::HashAgg {
            explain_meta,
            child,
            pushed_partial,
        } => PhysicalPlan::HashAgg {
            explain_meta,
            pushed_partial,
            child: Box::new(set_reader_filtered_est(*child, below_est)),
        },
        PhysicalPlan::Projection {
            exprs,
            child,
            explain_meta,
            ..
        } => PhysicalPlan::Projection {
            explain_meta: ExplainMeta {
                projection_est: None,
                ..explain_meta
            },
            exprs,
            child: Box::new(set_reader_filtered_est(*child, below_est)),
        },
        PhysicalPlan::Selection {
            filter,
            child,
            explain_meta:
                explain_meta @ ExplainMeta {
                    selection_est: est_rows,
                    ..
                },
        } => PhysicalPlan::Selection {
            explain_meta: ExplainMeta {
                selection_est: est_rows,
                ..explain_meta
            },
            filter,
            child: Box::new(set_reader_filtered_est(*child, below_est)),
        },
        PhysicalPlan::TableReader {
            table,
            partitions,
            pushed,
            explain_meta:
                ExplainMeta {
                    partition_access,
                    partition_names,
                    stats_pseudo,
                    ..
                },
            ..
        } => PhysicalPlan::TableReader {
            table,
            partitions,
            // Negative marker: -below_est means "use |row_count| as filtered est;
            // scan est is still 10000 when stats_pseudo".
            row_count: -below_est,
            keep_order: false,
            pushed,
            explain_meta: ExplainMeta {
                partition_access,
                partition_names,
                filtered_est: None,
                stats_pseudo,
                ..Default::default()
            },
        },
        other => other,
    }
}

/// True when every aggregate referenced by a residual HAVING predicate is also
/// projected by the SELECT list, so the aggregate output names it.
fn residual_aggs_projected(residual: &[ExprNode], select: &SelectStmt) -> bool {
    let projected: Vec<String> = select
        .fields
        .iter()
        .filter(|f| expr_has_agg(&f.expr))
        .map(|f| f.expr.restore_string())
        .collect();
    residual.iter().all(|expr| {
        let mut aggs = Vec::new();
        collect_agg_texts(expr, &mut aggs);
        aggs.iter()
            .all(|text| projected.iter().any(|p| p.eq_ignore_ascii_case(text)))
    })
}

fn collect_agg_texts(expr: &ExprNode, out: &mut Vec<String>) {
    match expr {
        ExprNode::Func(f) if is_agg_name(&f.name) => {
            out.push(expr.restore_string());
        }
        ExprNode::Func(f) => f.args.iter().for_each(|a| collect_agg_texts(a, out)),
        ExprNode::Binary(b) => {
            collect_agg_texts(&b.left, out);
            collect_agg_texts(&b.right, out);
        }
        ExprNode::Unary(u) => collect_agg_texts(&u.expr, out),
        ExprNode::Cast(c) => collect_agg_texts(&c.expr, out),
        ExprNode::InList(l) => {
            collect_agg_texts(&l.expr, out);
            for item in &l.list {
                collect_agg_texts(item, out);
            }
        }
        ExprNode::Between(b) => {
            collect_agg_texts(&b.expr, out);
            collect_agg_texts(&b.low, out);
            collect_agg_texts(&b.high, out);
        }
        ExprNode::IsNull(i) => collect_agg_texts(&i.expr, out),
        ExprNode::QuantifiedCmp(q) => collect_agg_texts(&q.expr, out),
        ExprNode::InSubquery(i) => collect_agg_texts(&i.expr, out),
        ExprNode::Row(r) => {
            for item in &r.exprs {
                collect_agg_texts(item, out);
            }
        }
        _ => {}
    }
}

/// Rewrite the aggregates of a residual HAVING predicate to the aggregate
/// executor's output columns (`gt(count(*), 100)` → `gt(Column#4, 100)`),
/// resolving each aggregate to the output id the plan's `funcs:` list declares.
fn rewrite_having_agg_refs(expr: ExprNode, select: &SelectStmt, plan: &PhysicalPlan) -> ExprNode {
    let outputs = aggregate_output_columns(plan, select);
    let mut cursor = vec![0usize; outputs.len()];
    rewrite_expr(expr, &outputs, &mut cursor)
}

/// `(aggregate name, output column id)` for the plan's top aggregate, in select
/// list order. Parses `funcs:count(Column#5)->Column#4` segments.
fn aggregate_output_columns(plan: &PhysicalPlan, _select: &SelectStmt) -> Vec<(String, u32)> {
    let info = match plan {
        PhysicalPlan::HashAgg { explain_meta, .. }
        | PhysicalPlan::StreamAgg { explain_meta, .. } => {
            explain_meta.info.as_deref().unwrap_or_default()
        }
        _ => return Vec::new(),
    };
    let entries: Vec<(String, u32)> = info
        .split("funcs:")
        .skip(1)
        .filter_map(|part| {
            let part = part.trim_end_matches(", ").trim_end_matches(',');
            let name = part.split('(').next()?.trim().to_ascii_lowercase();
            let (_, out) = part.rsplit_once("->Column#")?;
            let out = out.trim().parse().ok()?;
            Some((name, out))
        })
        .filter(|(name, _)| is_agg_name(name))
        .collect();
    entries
}

fn rewrite_expr(expr: ExprNode, outputs: &[(String, u32)], cursor: &mut [usize]) -> ExprNode {
    match expr {
        ExprNode::Func(f) if is_agg_name(&f.name) => {
            let name = f.name.to_ascii_lowercase();
            // The aggregate appears among the select list's aggregates; the
            // first still-unconsumed match wins (HAVING may repeat one).
            let idx = outputs
                .iter()
                .enumerate()
                .position(|(i, (n, _))| *n == name && cursor.get(i).is_some_and(|used| *used == 0));
            let idx = idx.or_else(|| (!outputs.is_empty()).then_some(0));
            match idx {
                Some(i) => ExprNode::Column(ColumnNameExpr {
                    corr_agg_placeholder: false,
                    schema: None,
                    table: None,
                    name: format!("Column#{}", outputs[i].1),
                }),
                None => ExprNode::Func(f),
            }
        }
        ExprNode::Binary(mut b) => {
            b.left = Box::new(rewrite_expr(*b.left, outputs, cursor));
            b.right = Box::new(rewrite_expr(*b.right, outputs, cursor));
            ExprNode::Binary(b)
        }
        ExprNode::Unary(mut u) => {
            u.expr = Box::new(rewrite_expr(*u.expr, outputs, cursor));
            ExprNode::Unary(u)
        }
        ExprNode::Func(mut f) => {
            f.args = f
                .args
                .into_iter()
                .map(|a| rewrite_expr(a, outputs, cursor))
                .collect();
            ExprNode::Func(f)
        }
        ExprNode::QuantifiedCmp(mut q) => {
            q.expr = Box::new(rewrite_expr(*q.expr, outputs, cursor));
            ExprNode::QuantifiedCmp(q)
        }
        ExprNode::InSubquery(mut i) => {
            i.expr = Box::new(rewrite_expr(*i.expr, outputs, cursor));
            ExprNode::InSubquery(i)
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sealdb_parser::Parser;

    fn parse_having(sql: &str) -> (SelectStmt, ExprNode) {
        let stmt = Parser::new().parse_one_stmt(sql).unwrap();
        let sel = match stmt {
            sealdb_parser::ast::Statement::Select(s) => s,
            _ => panic!("select"),
        };
        let having = sel.having.clone().unwrap();
        (sel, having)
    }

    #[test]
    fn splits_group_cols_from_avg() {
        let (sel, having) = parse_having(
            "select a, b, avg(c) from t group by a, b, c having (a > 1) and (b > 2) and (avg(c) > 3)",
        );
        let (push, resid) = split_having(&having, &sel);
        assert_eq!(push.len(), 2, "{push:?}");
        assert_eq!(resid.len(), 1, "{resid:?}");
        assert!(expr_has_agg(&resid[0]));
    }

    #[test]
    fn extracts_pushable_from_or_with_avg_arm() {
        let (sel, having) = parse_having(
            "select a, b, avg(c) from t group by a, b, c having (a > 1 and avg(c) > 1) or (a < 3)",
        );
        let (push, resid) = split_having(&having, &sel);
        assert_eq!(resid.len(), 1);
        assert_eq!(push.len(), 1, "{push:?}");
        assert!(!expr_has_agg(&push[0]));
    }

    #[test]
    fn does_not_extract_from_or_with_pure_agg_arm() {
        let (sel, having) = parse_having(
            "select a, b, avg(c) from t group by a, b, c having (a > 1 or avg(c) > 1) and (a < 3)",
        );
        let (push, resid) = split_having(&having, &sel);
        assert_eq!(push.len(), 1, "{push:?}");
        assert!(matches!(
            &push[0],
            ExprNode::Binary(b) if matches!(b.op, Op::Lt)
        ));
        assert_eq!(resid.len(), 1);
        assert!(expr_has_agg(&resid[0]));
    }

    #[test]
    fn pushable_selectivity_reuses_pseudo_model() {
        let (sel_stmt, having) = parse_having(
            "select a, b, avg(c) from t group by a, b, c having (a > 1) and (a > 2) and (b > 2)",
        );
        let (push, _) = split_having(&having, &sel_stmt);
        // Same-column ranges intersect, distinct columns multiply: 1/3 * 1/3.
        let sel = pushable_sel(&push);
        assert!((sel - 1.0 / 9.0).abs() < 1e-9, "sel={sel}");

        let (_, covering) =
            parse_having("select a, count(*) from t group by a having (a > 1 or a < 3)");
        // Covering OR merges into the full (MinNotNull, MaxValue) range: 9990.
        let sel = pushable_sel(&covering.split_cnf());
        assert!((sel - 0.999).abs() < 1e-9, "sel={sel}");

        let (_, eq) = parse_having("select a, count(*) from t group by a having a = 1");
        let sel = pushable_sel(&eq.split_cnf());
        assert!((sel - 0.001).abs() < 1e-9, "sel={sel}");
    }

    #[test]
    fn agg_over_join_est_uses_structural_group_count() {
        let join = PhysicalPlan::IndexJoin {
            outer: Box::new(PhysicalPlan::TableDual { row_count: 1 }),
            inner: Box::new(PhysicalPlan::TableDual { row_count: 1 }),
            explain_meta: crate::core::physical_plans::ExplainMeta {
                index_join_est: 100.0,
                info: Some("inner join".into()),
                ..Default::default()
            },
        };
        let est = agg_over_join_est(2, &join).expect("join aggregate estimate");
        assert!((est - 100.0 * 0.8 * 0.8).abs() < 1e-9, "est={est}");
        assert!(agg_over_join_est(2, &PhysicalPlan::TableDual { row_count: 1 }).is_none());
    }
}
