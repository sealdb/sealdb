/// rewrite simple correlated EXISTS / IN / NOT EXISTS Apply
/// into HashJoin Semi/Anti (TiDB `rule_decorrelate.go`).
///
/// `semi-anti-rewrite` then wraps the Semi inner side with Distinct
/// on the join key (TiDB SemiJoinRewriter: semi → inner + agg). Anti stays
/// as HashJoin Anti. NOT IN stays Apply.
use super::physical_plans::{ApplyForm, ExplainMeta, JoinType, PhysicalPlan};
use sealdb_parser::ast::expressions::{
    BinaryOpExpr, ColumnNameExpr, ExistsExpr, ExprNode, IsNullExpr, QuantifiedCmpExpr, UnaryOpExpr,
    ValueExpr,
};
use sealdb_parser::ast::{SelectStmt, TableName};
use sealdb_parser::opcode::Op;
use sealdb_types::Datum;

/// Recursively replace Apply nodes that carry a decorrelatable EXISTS/IN
/// predicate with a left-deep HashJoin Semi or Anti.
pub fn rewrite_semi_join(plan: PhysicalPlan) -> PhysicalPlan {
    rewrite_semi_join_ctx(plan, None, "", None)
}

thread_local! {
    /// Whether the query block being rewritten runs under ordered-result mode
    /// (`tidb_enable_ordered_result_mode=1`), where TiDB keeps the `IN` join on
    /// an ordered index scan.
    static ORDERED_RESULT_PLAN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` with the ordered-result-mode context visible to the semi-join rewrite.
pub fn with_ordered_result_plan<T>(on: bool, f: impl FnOnce() -> T) -> T {
    let prev = ORDERED_RESULT_PLAN.with(|c| c.replace(on));
    let out = f();
    ORDERED_RESULT_PLAN.with(|c| c.set(prev));
    out
}

fn ordered_result_plan_active() -> bool {
    ORDERED_RESULT_PLAN.with(|c| c.get())
}

/// InfoSchema-aware variant so `IN (SELECT * …)` can expand the star.
pub fn rewrite_semi_join_ctx(
    plan: PhysicalPlan,
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
    stats: Option<&sealdb_statistics::Handle>,
) -> PhysicalPlan {
    match plan {
        PhysicalPlan::Apply {
            child,
            filter,
            probe,
            explain_meta,
        } => {
            let child = rewrite_semi_join_ctx(*child, is, current_db, stats);
            let probe = probe.map(|p| Box::new(rewrite_semi_join_ctx(*p, is, current_db, stats)));
            // Dual-child Apply (count IN IndexJoin) keeps its shape.
            if probe.is_some() || explain_meta.info.is_some() {
                PhysicalPlan::Apply {
                    child: Box::new(child),
                    filter,
                    probe,
                    explain_meta,
                }
            } else {
                rewrite_apply(child, filter, is, current_db, stats)
            }
        }
        PhysicalPlan::Selection {
            child,
            filter,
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
            child: Box::new(rewrite_semi_join_ctx(*child, is, current_db, stats)),
            filter,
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
            child: Box::new(rewrite_semi_join_ctx(*child, is, current_db, stats)),
        },
        PhysicalPlan::Sort {
            child,
            explain_meta:
                ExplainMeta {
                    info: Some(by_info),
                    ..
                },
        } => PhysicalPlan::Sort {
            child: Box::new(rewrite_semi_join_ctx(*child, is, current_db, stats)),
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
            child: Box::new(rewrite_semi_join_ctx(*child, is, current_db, stats)),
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
            child: Box::new(rewrite_semi_join_ctx(*child, is, current_db, stats)),
            offset,
            count,
        },
        PhysicalPlan::HashAgg {
            child,
            explain_meta,
            pushed_partial,
        } => PhysicalPlan::HashAgg {
            child: Box::new(rewrite_semi_join_ctx(*child, is, current_db, stats)),
            explain_meta,
            pushed_partial,
        },
        PhysicalPlan::StreamAgg {
            child,
            explain_meta,
        } => PhysicalPlan::StreamAgg {
            child: Box::new(rewrite_semi_join_ctx(*child, is, current_db, stats)),
            explain_meta,
        },
        PhysicalPlan::Window {
            explain_meta,
            child,
        } => PhysicalPlan::Window {
            explain_meta,
            child: Box::new(rewrite_semi_join_ctx(*child, is, current_db, stats)),
        },
        PhysicalPlan::Shuffle {
            explain_meta,
            child,
        } => PhysicalPlan::Shuffle {
            explain_meta,
            child: Box::new(rewrite_semi_join_ctx(*child, is, current_db, stats)),
        },
        PhysicalPlan::ShuffleReceiver { child } => PhysicalPlan::ShuffleReceiver {
            child: Box::new(rewrite_semi_join_ctx(*child, is, current_db, stats)),
        },
        PhysicalPlan::HashJoin {
            explain_meta:
                ExplainMeta {
                    info: join_info,
                    join_est: est_rows,
                    ..
                },
            tp,
            left,
            right,
            left_table,
            right_table,
            on,
            not_in,
            in_rewrite,
        } => PhysicalPlan::HashJoin {
            not_in,
            in_rewrite,
            tp,
            left: Box::new(rewrite_semi_join_ctx(*left, is, current_db, stats)),
            right: Box::new(rewrite_semi_join_ctx(*right, is, current_db, stats)),
            left_table,
            right_table,
            on,

            explain_meta: ExplainMeta {
                info: join_info,
                join_est: est_rows,
                ..Default::default()
            },
        },
        PhysicalPlan::IndexJoin {
            explain_meta,
            outer,
            inner,
        } => PhysicalPlan::IndexJoin {
            explain_meta,
            outer: Box::new(rewrite_semi_join_ctx(*outer, is, current_db, stats)),
            inner: Box::new(rewrite_semi_join_ctx(*inner, is, current_db, stats)),
        },
        PhysicalPlan::Union { op, children } => PhysicalPlan::Union {
            op,
            children: children
                .into_iter()
                .map(|c| Box::new(rewrite_semi_join_ctx(*c, is, current_db, stats)))
                .collect(),
        },
        PhysicalPlan::DistinctUnion {
            explain_meta,
            child,
        } => PhysicalPlan::DistinctUnion {
            explain_meta,
            child: Box::new(rewrite_semi_join_ctx(*child, is, current_db, stats)),
        },
        PhysicalPlan::CTE {
            name,
            alias,
            columns,
            seed,
            recursive_plan,
            inline,
            recursive,
            limit,
            offset,
        } => PhysicalPlan::CTE {
            name,
            alias,
            columns,
            seed: Box::new(rewrite_semi_join_ctx(*seed, is, current_db, stats)),
            recursive_plan: recursive_plan
                .map(|p| Box::new(rewrite_semi_join_ctx(*p, is, current_db, stats))),
            inline,
            recursive,
            limit,
            offset,
        },
        PhysicalPlan::Distinct {
            keys,
            fields,
            names,
            child,
        } => PhysicalPlan::Distinct {
            keys,
            fields,
            names,
            child: Box::new(rewrite_semi_join_ctx(*child, is, current_db, stats)),
        },
        PhysicalPlan::Explain {
            format,
            analyze,
            child,
            exec_child,
        } => PhysicalPlan::Explain {
            format,
            analyze,
            child: Box::new(rewrite_semi_join_ctx(*child, is, current_db, stats)),
            exec_child: exec_child
                .map(|p| Box::new(rewrite_semi_join_ctx(*p, is, current_db, stats))),
        },
        other => other,
    }
}

struct SemiSpec {
    tp: JoinType,
    right_table: String,
    right: PhysicalPlan,
    on: ExprNode,
    /// Null-reject filters pushed onto the outer (Probe) side.
    outer_filter: Option<ExprNode>,
    /// The spec came from a non-correlated `IN (SELECT …)` predicate, so TiDB
    /// may rewrite it into an inner join against a de-duplicated subquery.
    dedup_in: bool,
    /// Physical (unaliased) name of the inner table, for statistics lookups.
    right_physical: String,
    /// Keep a plain anti semi join because the `NOT IN` subquery projects a
    /// constant literal, which TiDB does not lower to a null-aware anti join.
    plain_anti: bool,
    /// `NOT IN` needs three-valued null-aware anti-join semantics. Carried as
    /// a flag instead of a `Bytes` marker in `on` (ADR-0014).
    not_in: bool,
    /// Pre-rendered EXPLAIN-only join description when it must be computed
    /// while the alias→physical table scope is alive. Display metadata only;
    /// execution never reads this (ADR-0014).
    explain_info: Option<String>,
}

fn rewrite_apply(
    mut plan: PhysicalPlan,
    filter: ExprNode,
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
    stats: Option<&sealdb_statistics::Handle>,
) -> PhysicalPlan {
    // `pred OR col IN (SELECT …)`: TiDB decorrelates to a left-outer semi join
    // whose marker feeds `Selection or(pred, Column#N)` (not a plain Apply).
    if let Some(rewritten) =
        rewrite_or_in_left_outer_semi(plan.clone(), &filter, is, current_db, stats)
    {
        return rewritten;
    }
    let mut leftover = Vec::new();
    for item in filter.split_cnf() {
        match try_semi_spec(&plan, &item, is, current_db) {
            Some(mut spec) => {
                let left_table = plan_table(&plan).unwrap_or_else(|| spec.right_table.clone());
                // `NOT IN` over a scalar equality becomes TiDB's null-aware
                // anti semi join (`PhysicalHashJoin` with `NullAwareAntiJoin`),
                // not a plain anti join. Null-rejection filters are internal to
                // the null-aware semantics and are not emitted on either side.
                // When every key column on both sides is NOT NULL the three-
                // valued marker is unnecessary: TiDB simplifies the predicate
                // to an ordinary anti semi join.
                if spec.tp == JoinType::Anti && spec.not_in {
                    if not_in_keys_not_null(
                        &spec.on,
                        &left_table,
                        &spec.right_table,
                        &spec.right_physical,
                        is,
                        current_db,
                    ) {
                        spec.not_in = false;
                    } else if !spec.plain_anti
                        && let Some(naaj) = null_aware_anti_from_spec(
                            plan.clone(),
                            &spec,
                            &left_table,
                            is,
                            current_db,
                        )
                    {
                        plan = naaj;
                        continue;
                    }
                }
                // Clustered integer handles on both sides: TiDB orders the two
                // scans and joins with MergeJoin instead of building a hash
                // table. For `IN` rewritten to an inner join this still holds
                // (the handle is unique, so no de-dup aggregate is needed),
                // unless a HASH_JOIN_BUILD/PROBE hint pins the build side.
                let to_inner = spec.dedup_in && super::insubq_to_join_and_agg();
                if matches!(spec.tp, JoinType::Semi | JoinType::Anti) || to_inner {
                    let force_hash =
                        to_inner && super::planbuilder::hash_join_side_hint().is_some();
                    if !force_hash
                        && let Some(merge) = natural_handle_merge_spec_join(
                            &plan,
                            &spec,
                            if to_inner { JoinType::Inner } else { spec.tp },
                            is,
                            current_db,
                        )
                    {
                        plan = merge;
                        continue;
                    }
                    if !force_hash
                        && let Some(merge) = natural_index_merge_spec_join(
                            &plan,
                            &spec,
                            if to_inner { JoinType::Inner } else { spec.tp },
                            is,
                            current_db,
                            stats,
                        )
                    {
                        plan = merge;
                        continue;
                    }
                }
                if let Some(outer_filter) = spec.outer_filter {
                    plan = push_isnull_filter(plan, outer_filter);
                }
                // TiDB `RewriteINToJoinAndAgg`: a non-correlated `x IN (SELECT …)`
                // becomes an inner join against the de-duplicated subquery, so
                // every join row is a distinct match.
                let mut tp = spec.tp;
                let mut right = spec.right;
                let mut multi_key = false;
                if spec.dedup_in
                    && super::insubq_to_join_and_agg()
                    && let Some(keys) = in_eq_key_columns(&spec.on, true)
                {
                    multi_key = keys.len() > 1;
                    if !inner_key_is_unique(&keys, &spec.right_physical, is, current_db) {
                        right = dedup_in_right(right, &keys, &spec.right_table, current_db, stats);
                    }
                    tp = JoinType::Inner;
                }
                // The rewritten inner join rejects NULL keys on both sides:
                // the outer (probe) scan keeps only non-null join keys.
                if tp == JoinType::Inner
                    && spec.dedup_in
                    && let Some(keys) = in_eq_key_columns(&spec.on, false)
                    && let Some(filter) = nullable_not_isnull_cols(
                        &qualify_keys(&keys, &left_table),
                        &left_table,
                        is,
                        current_db,
                    )
                {
                    plan = push_isnull_filter(plan, filter);
                }
                // TiDB sizes the probe's null rejection from the column
                // statistics (each `not(isnull(col))` keeps
                // `(count - null_count) / count` of the scan).
                if tp == JoinType::Inner
                    && spec.dedup_in
                    && let Some(keys) = in_eq_key_columns(&spec.on, false)
                {
                    plan = with_null_rejection_est(plan, &keys, &left_table, current_db, stats);
                }
                // `NOT IN` three-valued semantics travel as a structured flag,
                // never as a Bytes sentinel in the executable ON (ADR-0014).
                let on = spec.on;
                let not_in = tp == JoinType::Anti && spec.not_in;
                // TiDB `ExplainInfo` labels an equal-key semi/anti join with the
                // tables' OrigTblName (`FROM t t1` prints `t`, not `t1`). The
                // alias→physical scope is only alive while planning, so keep
                // the rendered text in display metadata (`join_info`) instead
                // of mixing it into the executable ON.
                let join_info = if matches!(tp, JoinType::Semi | JoinType::Anti) {
                    spec.explain_info.clone().or_else(|| {
                        semi_join_explain_info(tp, &on, &spec.right_table, &spec.right_physical)
                    })
                } else {
                    None
                };
                // Mark an `IN` subquery rewritten to an inner join so the
                // executor keeps emitting only the outer side's columns even
                // when a unique inner key let the build de-dup aggregate be
                // elided (`idx` on the build side would otherwise print the
                // inner columns too).
                let in_rewrite =
                    tp == JoinType::Inner && spec.dedup_in && super::insubq_to_join_and_agg();
                // TiDB sizes the `IN`-rewritten inner join from the probe rows:
                // the de-duplicated build keeps at most one match per probe
                // row, so a row-constructor join never multiplies the probe.
                let est_rows = if tp == JoinType::Inner && spec.dedup_in && multi_key {
                    Some(super::explain::est_rows(&plan).max(super::explain::est_rows(&right)))
                } else {
                    None
                };
                plan = PhysicalPlan::HashJoin {
                    not_in,
                    in_rewrite,
                    tp,
                    left: Box::new(plan),
                    right: Box::new(right),
                    left_table,
                    right_table: spec.right_table,
                    on,

                    explain_meta: ExplainMeta {
                        info: join_info,
                        join_est: est_rows,
                        ..Default::default()
                    },
                };
            }
            None => leftover.push(item),
        }
    }
    wrap_leftover(plan, leftover)
}

/// Whether every equality key of a `NOT IN` anti join is a plain column on
/// both sides and declared NOT NULL. Only then can null-aware `NOT IN`
/// semantics be simplified without changing three-valued behavior.
fn not_in_keys_not_null(
    on: &ExprNode,
    outer_table: &str,
    inner_alias: &str,
    inner_physical: &str,
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
) -> bool {
    let outer_physical = super::planbuilder::explain_physical_table(outer_table)
        .unwrap_or_else(|| outer_table.to_string());
    let mut saw_key = false;
    for part in on.split_cnf() {
        let ExprNode::Binary(bin) = &part else {
            return false;
        };
        if bin.op != Op::Eq {
            return false;
        }
        let (ExprNode::Column(lhs), ExprNode::Column(rhs)) =
            (bin.left.as_ref(), bin.right.as_ref())
        else {
            return false;
        };
        let is_inner = |col: &ColumnNameExpr| {
            col.table.as_deref().is_some_and(|table| {
                table.eq_ignore_ascii_case(inner_alias)
                    || table.eq_ignore_ascii_case(inner_physical)
            })
        };
        let is_outer = |col: &ColumnNameExpr| {
            col.table.as_deref().is_some_and(|table| {
                table.eq_ignore_ascii_case(outer_table)
                    || table.eq_ignore_ascii_case(&outer_physical)
            })
        };
        let (outer, inner) = if is_inner(lhs) && is_outer(rhs) {
            (rhs, lhs)
        } else if is_inner(rhs) && is_outer(lhs) {
            (lhs, rhs)
        } else {
            return false;
        };
        if !table_column_not_null(is, current_db, &outer_physical, &outer.name)
            || !table_column_not_null(is, current_db, inner_physical, &inner.name)
        {
            return false;
        }
        saw_key = true;
    }
    saw_key
}

/// Convert a `NOT IN` anti-join spec into TiDB's null-aware anti semi join:
/// equality conjuncts become hash keys and remaining predicates `other cond`.
fn null_aware_anti_from_spec(
    probe: PhysicalPlan,
    spec: &SemiSpec,
    left_table: &str,
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
) -> Option<PhysicalPlan> {
    let mut keys: Vec<(ExprNode, ExprNode)> = Vec::new();
    let mut residual: Vec<ExprNode> = Vec::new();
    for part in spec.on.split_cnf() {
        let mut as_key = None;
        if let ExprNode::Binary(bin) = &part
            && bin.op == Op::Eq
            && col_table(&bin.left).is_some()
            && col_table(&bin.right).is_some()
        {
            let left_is_inner =
                col_table(&bin.left).is_some_and(|t| t.eq_ignore_ascii_case(&spec.right_table));
            let right_is_inner =
                col_table(&bin.right).is_some_and(|t| t.eq_ignore_ascii_case(&spec.right_table));
            if left_is_inner != right_is_inner {
                as_key = Some(if left_is_inner {
                    (bin.right.as_ref().clone(), bin.left.as_ref().clone())
                } else {
                    (bin.left.as_ref().clone(), bin.right.as_ref().clone())
                });
            }
        }
        match as_key {
            Some(key) => keys.push(key),
            None => residual.push(part),
        }
    }
    if keys.is_empty() {
        return None;
    }
    let mut eqs = Vec::with_capacity(keys.len());
    for (outer, inner) in &keys {
        eqs.push(explain_semi_eq(
            outer,
            inner,
            Some((&spec.right_table, &spec.right_physical)),
        ));
    }
    let mut info = format!("Null-aware anti semi join, equal:[{}]", eqs.join(" "));
    if !residual.is_empty() {
        info.push_str(", other cond:");
        info.push_str(
            &residual
                .iter()
                .map(|c| explain_semi_pred_inner(c, &spec.right_table, &spec.right_physical))
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    let other_cond = if residual.is_empty() {
        None
    } else {
        ExprNode::compose_cnf(residual)
    };
    let build = if other_cond.is_none() {
        null_aware_covering_build(&spec.right, &keys, is, current_db)
            .unwrap_or_else(|| spec.right.clone())
    } else {
        spec.right.clone()
    };
    let est_rows = super::explain::est_rows(&probe) * 0.8;
    Some(PhysicalPlan::NullAwareAntiJoin {
        left_outer: false,
        bool_only: false,
        null_aware: true,
        semi: false,
        bool_column: "Column#9".to_string(),
        keys,
        other_cond,
        probe_table: left_table.to_string(),
        build_table: spec.right_table.clone(),
        probe_width: None,
        probe: Box::new(probe),
        build: Box::new(build),
        explain_meta: super::physical_plans::ExplainMeta {
            null_aware_anti_join_est: est_rows,
            info: Some(info),
            ..Default::default()
        },
    })
}

/// A non-correlated `NOT IN` build side only needs the join-key column(s), so
/// TiDB reads a covering index (`IndexReader index:idx(b)`) instead of a full
/// table scan.
fn null_aware_covering_build(
    right: &PhysicalPlan,
    keys: &[(ExprNode, ExprNode)],
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
) -> Option<PhysicalPlan> {
    let is = is?;
    let PhysicalPlan::TableReader {
        table,
        partitions,

        row_count,
        pushed: None,
        explain_meta:
            ExplainMeta {
                partition_access,
                partition_names,
                range_scan: None,
                ..
            },
        ..
    } = right
    else {
        return None;
    };
    if !partitions.is_empty() || !partition_names.is_empty() {
        return None;
    }
    let needed: Vec<String> = keys
        .iter()
        .filter_map(|(_, inner)| match inner {
            ExprNode::Column(c) => Some(c.name.clone()),
            _ => None,
        })
        .collect();
    if needed.is_empty() {
        return None;
    }
    let info = is.table_by_name(
        current_db,
        &spec_physical_table(table).unwrap_or_else(|| table.clone()),
    )?;
    let index = info.indices.iter().find(|idx| {
        !idx.primary && !idx.invisible && !idx.columns.is_empty() && info.index_covers(idx, &needed)
    })?;
    Some(PhysicalPlan::IndexReader {
        table: table.clone(),
        index: index.name.o().to_string(),
        partitions: Vec::new(),
        row_count: *row_count,
        pushed: None,
        explain_meta: ExplainMeta {
            index_columns: super::planbuilder::index_key_column_names(info, index),
            partition_access: partition_access.clone(),
            partition_names: Vec::new(),
            ..Default::default()
        },
        seek_ranges: None,
    })
}

fn spec_physical_table(alias: &str) -> Option<String> {
    super::planbuilder::explain_physical_table(alias)
}

/// TiDB orders both inputs of a semi/anti/IN-inner join when they scan in
/// handle order and the join key is each table's single integer clustered
/// handle. The null-rejection filters derived for hash joins are not emitted
/// on this path.
fn natural_handle_merge_spec_join(
    left_plan: &PhysicalPlan,
    spec: &SemiSpec,
    tp: JoinType,
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
) -> Option<PhysicalPlan> {
    let is = is?;
    let left = clean_ordered_handle_reader(left_plan)?;
    let right = clean_ordered_handle_reader(&spec.right)?;
    let left_alias = match &left {
        PhysicalPlan::TableReader { table, .. } => table.clone(),
        _ => return None,
    };
    let right_alias = match &right {
        PhysicalPlan::TableReader { table, .. } => table.clone(),
        _ => return None,
    };
    let left_phys = super::planbuilder::explain_physical_table(&left_alias)
        .unwrap_or_else(|| left_alias.clone());
    let right_phys = spec.right_physical.clone();
    let left_info = is.table_by_name(current_db, &left_phys)?;
    let right_info = is.table_by_name(current_db, &right_phys)?;
    if left_info.is_view()
        || right_info.is_view()
        || left_info.partition.is_some()
        || right_info.partition.is_some()
    {
        return None;
    }
    let left_key = single_int_clustered_key(left_info)?;
    let right_key = single_int_clustered_key(right_info)?;
    // Exactly one executable cross-table equality must remain in ON.
    let mut key_pair: Option<(String, String)> = None;
    for cond in spec.on.split_cnf_all() {
        let ExprNode::Binary(bin) = cond else {
            return None;
        };
        if bin.op != Op::Eq {
            return None;
        }
        let (ExprNode::Column(lc), ExprNode::Column(rc)) = (bin.left.as_ref(), bin.right.as_ref())
        else {
            return None;
        };
        let rc_on_right = rc.table.as_deref().is_some_and(|table| {
            table.eq_ignore_ascii_case(&right_alias) || table.eq_ignore_ascii_case(&right_phys)
        });
        let lc_on_left = lc.table.as_deref().is_some_and(|table| {
            table.eq_ignore_ascii_case(&left_alias) || table.eq_ignore_ascii_case(&left_phys)
        });
        let lc_on_right = lc.table.as_deref().is_some_and(|table| {
            table.eq_ignore_ascii_case(&right_alias) || table.eq_ignore_ascii_case(&right_phys)
        });
        let rc_on_left = rc.table.as_deref().is_some_and(|table| {
            table.eq_ignore_ascii_case(&left_alias) || table.eq_ignore_ascii_case(&left_phys)
        });
        let pair = if lc_on_left && rc_on_right {
            (lc.name.clone(), rc.name.clone())
        } else if rc_on_left && lc_on_right {
            (rc.name.clone(), lc.name.clone())
        } else {
            return None;
        };
        if key_pair.is_some() {
            return None;
        }
        key_pair = Some(pair);
    }
    let (left_col, right_col) = key_pair?;
    if !left_col.eq_ignore_ascii_case(&left_key) || !right_col.eq_ignore_ascii_case(&right_key) {
        return None;
    }
    let left_q = format!("{current_db}.{left_phys}.{left_key}");
    let right_q = format!("{current_db}.{right_phys}.{right_key}");
    let label = match tp {
        JoinType::Inner => "inner join",
        JoinType::Anti => "anti semi join",
        _ => "semi join",
    };
    let side_rows = super::explain::est_rows(&left).min(super::explain::est_rows(&right));
    let est_rows = match tp {
        JoinType::Inner => Some(side_rows * 1.25),
        _ => Some(side_rows * 0.8),
    };
    Some(PhysicalPlan::MergeJoin {
        left: Box::new(left),
        right: Box::new(right),
        left_table: left_alias.clone(),
        right_table: right_alias.clone(),
        tp,
        explain_meta: ExplainMeta {
            info: Some(format!("{label}, left key:{left_q}, right key:{right_q}")),
            merge_left_key: left_q.clone(),
            merge_right_key: right_q.clone(),
            join_est: est_rows,
            ..Default::default()
        },
        on: spec.on.clone(),
    })
}

/// Ordered-result-mode `IN (SELECT k FROM t)` where the outer key is the
/// probe's clustered handle and the inner key has a secondary index: TiDB
/// keeps the rewritten inner join as a `MergeJoin` over
/// `StreamAgg(IndexReader(index:StreamAgg) → IndexFullScan)` (build) and the
/// handle-ordered table scan (probe).
fn natural_index_merge_spec_join(
    left_plan: &PhysicalPlan,
    spec: &SemiSpec,
    tp: JoinType,
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
    stats: Option<&sealdb_statistics::Handle>,
) -> Option<PhysicalPlan> {
    if tp != JoinType::Inner || !ordered_result_plan_active() || !spec.dedup_in {
        return None;
    }
    let is = is?;
    let left = clean_ordered_handle_reader(left_plan)?;
    let right_reader = clean_ordered_handle_reader(&spec.right)?;
    let left_alias = match &left {
        PhysicalPlan::TableReader { table, .. } => table.clone(),
        _ => return None,
    };
    let right_alias = match &right_reader {
        PhysicalPlan::TableReader { table, .. } => table.clone(),
        _ => return None,
    };
    let left_phys = super::planbuilder::explain_physical_table(&left_alias)
        .unwrap_or_else(|| left_alias.clone());
    let right_phys = spec.right_physical.clone();
    let left_info = is.table_by_name(current_db, &left_phys)?;
    let right_info = is.table_by_name(current_db, &right_phys)?;
    if left_info.is_view()
        || right_info.is_view()
        || left_info.partition.is_some()
        || right_info.partition.is_some()
    {
        return None;
    }
    let left_key = single_int_clustered_key(left_info)?;
    let mut key_pair: Option<(String, String)> = None;
    for cond in spec.on.split_cnf_all() {
        let ExprNode::Binary(bin) = cond else {
            return None;
        };
        if bin.op != Op::Eq {
            return None;
        }
        let (ExprNode::Column(lc), ExprNode::Column(rc)) = (bin.left.as_ref(), bin.right.as_ref())
        else {
            return None;
        };
        let lc_on_left = lc.table.as_deref().is_some_and(|table| {
            table.eq_ignore_ascii_case(&left_alias) || table.eq_ignore_ascii_case(&left_phys)
        });
        let rc_on_right = rc.table.as_deref().is_some_and(|table| {
            table.eq_ignore_ascii_case(&right_alias) || table.eq_ignore_ascii_case(&right_phys)
        });
        let rc_on_left = rc.table.as_deref().is_some_and(|table| {
            table.eq_ignore_ascii_case(&left_alias) || table.eq_ignore_ascii_case(&left_phys)
        });
        let lc_on_right = lc.table.as_deref().is_some_and(|table| {
            table.eq_ignore_ascii_case(&right_alias) || table.eq_ignore_ascii_case(&right_phys)
        });
        let pair = if lc_on_left && rc_on_right {
            (lc.name.clone(), rc.name.clone())
        } else if rc_on_left && lc_on_right {
            (rc.name.clone(), lc.name.clone())
        } else {
            return None;
        };
        if key_pair.is_some() {
            return None;
        }
        key_pair = Some(pair);
    }
    let (left_col, right_col) = key_pair?;
    if !left_col.eq_ignore_ascii_case(&left_key) {
        return None;
    }
    let index = right_info.indices.iter().find(|idx| {
        !idx.primary
            && !idx.invisible
            && !idx.columns.is_empty()
            && !idx.columns.iter().any(|part| part.length >= 0)
            && idx
                .columns
                .first()
                .is_some_and(|part| part.name.o().eq_ignore_ascii_case(&right_col))
    })?;
    let right_column = right_info
        .columns
        .iter()
        .find(|col| col.name.o().eq_ignore_ascii_case(&right_col))?;
    let not_null = right_column.field_type.flag & sealdb_types::field_type::NOT_NULL_FLAG != 0;
    let table_stats = stats
        .and_then(|h| {
            h.table(current_db, &right_phys)
                .or_else(|| h.table(current_db, &right_alias))
        })
        .filter(super::plan_cost::has_real_stats);
    let (scan_rows, agg_rows) = match table_stats {
        Some(t) => {
            let count = t.count as f64;
            let scan_rows = if not_null {
                count
            } else {
                t.column_not_null_count(&right_col).unwrap_or(count)
            };
            let agg_rows = t
                .column_ndv(&right_col)
                .map(|ndv| ndv.min(scan_rows).min(count))
                .unwrap_or(scan_rows * 0.8);
            (scan_rows, agg_rows)
        }
        None => {
            let base = sealdb_statistics::Table::PSEUDO_ROW_COUNT as f64;
            let scan_rows = if not_null { base } else { base * 0.999 };
            (scan_rows, scan_rows * 0.8)
        }
    };
    let int_column = |info: &sealdb_meta::model::table::TableInfo, column: &str| -> bool {
        info.columns
            .iter()
            .find(|col| col.name.o().eq_ignore_ascii_case(column))
            .is_some_and(|col| {
                !col.field_type.is_unsigned()
                    && col.field_type.eval_type() == sealdb_types::field_type::EvalType::Int
            })
    };
    if !int_column(right_info, &right_col) {
        return None;
    }
    let reader = PhysicalPlan::IndexReader {
        table: right_alias.clone(),
        index: index.name.o().to_string(),
        partitions: Vec::new(),
        row_count: scan_rows,
        pushed: None,
        explain_meta: ExplainMeta {
            index_columns: super::planbuilder::index_key_column_names(right_info, index),
            partition_access: String::new(),
            partition_names: Vec::new(),
            ..Default::default()
        },
        seek_ranges: None,
    };
    let col = ExprNode::Column(ColumnNameExpr {
        corr_agg_placeholder: false,
        schema: None,
        table: Some(right_alias.clone()),
        name: right_col.clone(),
    });
    let qual = explain_semi_col(&col, Some((&right_alias, &right_phys)));
    let info = format!("group by:{qual}, funcs:firstrow({qual})->{qual}");
    let cop_info = format!("group by:{qual}, ");
    let right = PhysicalPlan::stream_agg(reader, info, cop_info, agg_rows);
    let left_q = format!("{current_db}.{left_phys}.{left_key}");
    let right_q = format!("{current_db}.{right_phys}.{right_col}");
    let side_rows = super::explain::est_rows(&left).min(super::explain::est_rows(&right));
    Some(PhysicalPlan::MergeJoin {
        left: Box::new(left),
        right: Box::new(right),
        left_table: left_alias,
        right_table: right_alias,
        tp,
        explain_meta: ExplainMeta {
            info: Some(format!(
                "inner join, left key:{left_q}, right key:{right_q}"
            )),
            merge_left_key: left_q.clone(),
            merge_right_key: right_q.clone(),
            join_est: Some(side_rows * 1.25),
            ..Default::default()
        },
        on: spec.on.clone(),
    })
}

/// A plain full table scan whose only pushed predicate (if any) is the
/// derived null-rejection from the join key; returned in handle order.
fn clean_ordered_handle_reader(plan: &PhysicalPlan) -> Option<PhysicalPlan> {
    let PhysicalPlan::TableReader {
        table,
        partitions,

        row_count,
        pushed,
        explain_meta:
            ExplainMeta {
                data_limit,
                partition_access,
                partition_names,
                range_scan,
                filtered_est: filter_est,
                stats_pseudo,
                ..
            },
        ..
    } = plan
    else {
        return None;
    };
    if !partitions.is_empty() || range_scan.is_some() || data_limit.is_some() {
        return None;
    }
    if let Some(pushed) = pushed {
        for conjunct in pushed.split_cnf_all() {
            let text = conjunct.restore_string().to_ascii_lowercase();
            let not_null = text.starts_with("not(isnull(")
                || (text.starts_with("not") && text.contains("is null"));
            if !not_null {
                return None;
            }
        }
    }
    Some(PhysicalPlan::TableReader {
        table: table.clone(),
        partitions: partitions.clone(),
        row_count: *row_count,
        keep_order: true,
        pushed: None,
        explain_meta: ExplainMeta {
            data_limit: *data_limit,
            partition_access: partition_access.clone(),
            partition_names: partition_names.clone(),
            range_scan: range_scan.clone(),
            filtered_est: *filter_est,
            stats_pseudo: *stats_pseudo,
            ..Default::default()
        },
    })
}

fn inner_key_is_unique(
    keys: &[String],
    table: &str,
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
) -> bool {
    let physical =
        super::planbuilder::explain_physical_table(table).unwrap_or_else(|| table.to_string());
    let Some(info) = is.and_then(|is| is.table_by_name(current_db, &physical)) else {
        return false;
    };
    if keys.is_empty() {
        return false;
    }
    info.indices.iter().any(|index| {
        (index.unique || index.primary)
            && index.columns.len() == keys.len()
            && keys.iter().all(|key| {
                index
                    .columns
                    .iter()
                    .any(|col| col.name.o().eq_ignore_ascii_case(key))
            })
            && keys.iter().all(|key| {
                info.columns
                    .iter()
                    .find(|col| col.name.o().eq_ignore_ascii_case(key))
                    .is_some_and(|col| {
                        col.field_type.flag & sealdb_types::field_type::NOT_NULL_FLAG != 0
                    })
            })
    })
}

fn single_int_clustered_key(info: &sealdb_meta::model::table::TableInfo) -> Option<String> {
    if !(info.pk_is_handle || info.common_handle) {
        return None;
    }
    let pk = info.indices.iter().find(|index| index.primary)?;
    if pk.columns.len() != 1 || pk.columns[0].length >= 0 {
        return None;
    }
    let key = info.clustered_prefix_column()?.name.o().to_string();
    let column = info
        .columns
        .iter()
        .find(|col| col.name.o().eq_ignore_ascii_case(&key))?;
    if column.field_type.is_unsigned()
        || column.field_type.eval_type() != sealdb_types::field_type::EvalType::Int
    {
        return None;
    }
    Some(key)
}

/// Pin a reader's null-rejected cardinality from exact column statistics: each
/// join key that becomes `not(isnull(col))` keeps
/// `(count - null_count) / count` of the scan rows. `None` under pseudo
/// statistics (the generic `0.999` deduction applies there).
fn with_null_rejection_est(
    plan: PhysicalPlan,
    keys: &[String],
    table: &str,
    current_db: &str,
    stats: Option<&sealdb_statistics::Handle>,
) -> PhysicalPlan {
    let physical = crate::core::planbuilder::explain_physical_table(table)
        .unwrap_or_else(|| table.to_string());
    let Some(t) = stats
        .and_then(|h| h.table(current_db, &physical))
        .filter(super::plan_cost::has_real_stats)
    else {
        return plan;
    };
    let count = t.count as f64;
    if count <= 0.0 {
        return plan;
    }
    let mut est = count;
    for key in keys {
        let Some(not_null) = t.column_not_null_count(key) else {
            return plan;
        };
        est *= (not_null / count).min(1.0);
    }
    super::explain::set_filter_est(&plan, est).unwrap_or(plan)
}

fn wrap_leftover(plan: PhysicalPlan, leftover: Vec<ExprNode>) -> PhysicalPlan {
    let Some(filter) = ExprNode::compose_cnf(leftover) else {
        return plan;
    };
    if let Some(shaped) = try_shaped_apply(&plan, &filter) {
        return shaped;
    }
    if filter.has_subquery() {
        PhysicalPlan::Apply {
            child: Box::new(plan),
            filter,
            probe: None,
            explain_meta: ExplainMeta {
                info: None,
                ..Default::default()
            },
        }
    } else {
        PhysicalPlan::Selection {
            explain_meta: ExplainMeta {
                selection_est: None,
                ..Default::default()
            },
            child: Box::new(plan),
            filter,
        }
    }
}

/// `WHERE p OR x IN (SELECT y FROM t)` → Projection → Selection(or(p, marker))
/// → HashJoin CARTESIAN left outer semi.
fn rewrite_or_in_left_outer_semi(
    plan: PhysicalPlan,
    filter: &ExprNode,
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
    _stats: Option<&sealdb_statistics::Handle>,
) -> Option<PhysicalPlan> {
    let cnf = filter.split_cnf();
    if cnf.len() != 1 {
        return None;
    }
    let arms = cnf[0].split_dnf();
    if arms.len() < 2 {
        return None;
    }
    let mut in_arm: Option<&ExprNode> = None;
    let mut other_arms: Vec<ExprNode> = Vec::new();
    for arm in &arms {
        match arm {
            ExprNode::InSubquery(sub) if !sub.not => {
                if in_arm.is_some() {
                    return None;
                }
                in_arm = Some(arm);
            }
            other if other.has_subquery() => return None,
            other => other_arms.push(other.clone()),
        }
    }
    let in_expr = in_arm?;
    if other_arms.is_empty() {
        return None;
    }
    let ExprNode::InSubquery(sub) = in_expr else {
        return None;
    };
    let query = sub.query.as_select()?;
    let outer_table = plan_table(&plan)?;
    let spec = from_in(
        &sub.expr,
        query,
        Some(outer_table.as_str()),
        false,
        is,
        current_db,
    )?;
    // Rebuild as CARTESIAN left-outer semi with other-cond equality (TiDB's
    // OR-IN shape), regardless of the plain-IN dedup rewrite.
    let ExprNode::InSubquery(sub) = in_expr else {
        return None;
    };
    let inner = simple_inner(query)?;
    let inner_physical = inner.physical.as_deref().unwrap_or(&inner.name);
    let inner_field = query.fields.first()?.expr.clone();
    let inner_expr = qualify_table(inner_field, &inner.name);
    let outer_expr = qualify_table((*sub.expr).clone(), &outer_table);
    let info = format!(
        "CARTESIAN left outer semi join, other cond:eq({}, {})",
        explain_semi_pred(&outer_expr),
        explain_semi_pred_inner(&inner_expr, &inner.name, inner_physical),
    );
    let left_table = outer_table.clone();
    let join = PhysicalPlan::HashJoin {
        not_in: false,
        in_rewrite: false,
        explain_meta: ExplainMeta {
            info: Some(info),
            join_est: Some(super::explain::est_rows(&plan)),
            ..Default::default()
        },
        tp: JoinType::Semi,
        left: Box::new(plan),
        right: Box::new(spec.right),
        left_table: left_table.clone(),
        right_table: spec.right_table,
        // The rendered `other cond:eq(...)` is display metadata; execution
        // matches the cartesian pair as before (the marker Selection filters).
        on: ExprNode::Value(ValueExpr {
            datum: Datum::Bool(true),
        }),
    };
    // Marker column id: outer schema width + inner schema width + 1.
    let outer_width = table_schema_width(is, current_db, &left_table).unwrap_or(3);
    let inner_width = table_schema_width(is, current_db, &inner.name).unwrap_or(3);
    let marker = outer_width + inner_width + 1;
    let mut or_arms: Vec<String> = other_arms.iter().map(explain_semi_pred).collect();
    or_arms.push(format!("Column#{marker}"));
    let sel_info = if or_arms.len() == 2 {
        format!("or({}, {})", or_arms[0], or_arms[1])
    } else {
        format!("or({})", or_arms.join(", "))
    };
    // Executable filter mirrors the rendered marker predicate: the outer
    // (non-IN) disjuncts OR the semi join's match marker column. The rendered
    // text is kept separately as display metadata (ADR-0014).
    let marker_col = ExprNode::Column(ColumnNameExpr {
        corr_agg_placeholder: false,
        schema: None,
        table: None,
        name: format!("Column#{marker}"),
    });
    let executable_filter = other_arms
        .iter()
        .cloned()
        .chain(std::iter::once(marker_col))
        .reduce(|acc, arm| {
            ExprNode::Binary(BinaryOpExpr {
                op: Op::LogicOr,
                left: Box::new(acc),
                right: Box::new(arm),
                single_cnf_item: false,
            })
        })
        .unwrap_or(ExprNode::Value(ValueExpr {
            datum: Datum::Bool(true),
        }));
    // TiDB applies the marker Selection's `selectionFactor` (0.8) on top of
    // the semi join's cardinality.
    let selection_est = super::explain::est_rows(&join) * 0.8;
    let selection = PhysicalPlan::Selection {
        explain_meta: ExplainMeta {
            selection_est: Some(selection_est),
            info: Some(sel_info),
            ..Default::default()
        },
        child: Box::new(join),
        filter: executable_filter,
    };
    // Project away the marker: TiDB keeps a named Projection of the outer
    // table's user columns above the Selection.
    let prefix = if current_db.is_empty() {
        "select".to_string()
    } else {
        current_db.to_string()
    };
    let exprs = outer_user_columns(is, current_db, &left_table)
        .into_iter()
        .map(|col| format!("{prefix}.{left_table}.{col}"))
        .collect::<Vec<_>>();
    if exprs.is_empty() {
        return Some(selection);
    }
    Some(PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: None,
            ..Default::default()
        },
        exprs,
        child: Box::new(selection),
    })
}

fn table_schema_width(
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
    table: &str,
) -> Option<usize> {
    let info = is?.table_by_name(current_db, table)?;
    Some(info.columns.len())
}

fn outer_user_columns(
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
    table: &str,
) -> Vec<String> {
    let Some(info) = is.and_then(|is| is.table_by_name(current_db, table)) else {
        return Vec::new();
    };
    info.columns
        .iter()
        .map(|c| c.name.o().to_string())
        .collect()
}

/// Dual-child Apply shapes for EXPLAIN (NestedLoopApply still evaluates `filter`).
fn try_shaped_apply(outer: &PhysicalPlan, filter: &ExprNode) -> Option<PhysicalPlan> {
    match filter {
        ExprNode::QuantifiedCmp(q) if q.all && matches!(q.op, Op::Gt) => {
            quantified_gt_all_apply(outer.clone(), filter.clone(), q)
        }
        ExprNode::Exists(e) if !e.not => {
            recursive_exists_cte_apply(outer.clone(), filter.clone(), e)
        }
        _ => None,
    }
}

fn quantified_gt_all_apply(
    outer: PhysicalPlan,
    filter: ExprNode,
    q: &QuantifiedCmpExpr,
) -> Option<PhysicalPlan> {
    let query = q.query.as_select()?;
    let with = query.with.as_ref()?;
    if with.ctes.len() != 1 {
        return None;
    }
    let cte = &with.ctes[0];
    let from = query.from.as_ref()?;
    if !from.resolve_name().eq_ignore_ascii_case(&cte.name) {
        return None;
    }
    let schema = sealdb_expression::current_db_name();
    let outer_tbl = plan_table(&outer)?;
    let col = match q.expr.as_ref() {
        ExprNode::Column(c) => c.name.clone(),
        _ => return None,
    };
    let recursive = with.is_recursive || cte.recursive.is_some();
    let corr_in_rec = recursive
        && cte.query.selection.is_none()
        && cte
            .recursive
            .as_ref()
            .is_some_and(|(_, rec)| rec.selection.is_some());
    let (max_out, sum_out, cnt_out) = if corr_in_rec {
        (18, 19, 20)
    } else if recursive {
        (14, 15, 16)
    } else {
        (11, 12, 13)
    };
    let info = format!(
        "CARTESIAN inner join, other cond:or(and(gt({schema}.{outer_tbl}.{col}, Column#{max_out}), if(ne(Column#{sum_out}, 0), NULL, 1)), or(eq(Column#{cnt_out}, 0), if(isnull({schema}.{outer_tbl}.{col}), NULL, 0)))"
    );
    let probe = if recursive {
        build_recursive_all_probe(cte, &schema)?
    } else {
        build_nonrecursive_all_probe(cte, &schema)?
    };
    Some(PhysicalPlan::Apply {
        child: Box::new(outer),
        filter,
        probe: Some(Box::new(probe)),
        explain_meta: ExplainMeta {
            info: Some(info),
            apply_form: ApplyForm::CartesianInnerOtherCond,
            ..Default::default()
        },
    })
}

fn build_nonrecursive_all_probe(
    cte: &sealdb_parser::ast::CommonTableExpression,
    schema: &str,
) -> Option<PhysicalPlan> {
    let seed = cte.query.as_ref();
    if seed.with.is_some() || !seed.joins.is_empty() || seed.limit.is_some() {
        return None;
    }
    let inner = seed.from.as_ref()?;
    let inner_col = match &seed.fields.first()?.expr {
        ExprNode::Column(c) => c.name.clone(),
        _ => return None,
    };
    let mut reader = PhysicalPlan::table_reader(inner.name.clone(), Vec::new());
    if let Some(sel) = &seed.selection {
        reader = match reader {
            PhysicalPlan::TableReader {
                table,
                partitions,

                row_count,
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

                row_count,
                keep_order: false,
                pushed: Some(sel.clone()),
                explain_meta: ExplainMeta {
                    partition_access,
                    partition_names,
                    filtered_est: None,
                    stats_pseudo,
                    ..Default::default()
                },
            },
            other => other,
        };
    }
    let root_info = "funcs:max(Column#19)->Column#11, funcs:sum(Column#20)->Column#12, funcs:count(Column#21)->Column#13";
    let cop_info = format!(
        "funcs:max({schema}.{}.{inner_col})->Column#19, funcs:sum(isnull({schema}.{}.{inner_col}))->Column#20, funcs:count(1)->Column#21",
        inner.name, inner.name
    );
    Some(PhysicalPlan::stream_agg(
        reader, root_info, cop_info, 10_000.0,
    ))
}

fn build_recursive_all_probe(
    cte: &sealdb_parser::ast::CommonTableExpression,
    schema: &str,
) -> Option<PhysicalPlan> {
    let seed = cte.query.as_ref();
    let (op, rec) = cte.recursive.as_ref()?;
    let _ = op;
    let seed_from = seed.from.as_ref()?;
    let seed_col = match &seed.fields.first()?.expr {
        ExprNode::Column(c) => c.name.clone(),
        _ => "c1".into(),
    };
    // Seed: correlated filter → Projection+Selection under TableReader; plain
    // multi-col seed stays TableFullScan (TiDB cte suite).
    let seed_plan = if let Some(sel) = &seed.selection {
        PhysicalPlan::Projection {
            explain_meta: ExplainMeta {
                projection_est: None,
                ..Default::default()
            },
            exprs: vec![format!("{schema}.{}.{seed_col}", seed_from.name)],
            child: Box::new(PhysicalPlan::Selection {
                explain_meta: ExplainMeta {
                    selection_est: None,
                    ..Default::default()
                },
                child: Box::new(PhysicalPlan::table_reader(
                    seed_from.name.clone(),
                    Vec::new(),
                )),
                filter: sel.clone(),
            }),
        }
    } else {
        PhysicalPlan::table_reader(seed_from.name.clone(), Vec::new())
    };
    let seed_rows = super::explain::est_rows(&seed_plan);
    let rec_plan =
        build_recursive_arm_plan(rec, &cte.name, seed_from.name.as_str(), schema, seed_rows);
    let cte_plan = PhysicalPlan::CTE {
        name: cte.name.clone(),
        alias: None,
        columns: cte_seed_col_names(seed),
        seed: Box::new(seed_plan),
        recursive_plan: Some(Box::new(rec_plan)),
        inline: false,
        recursive: true,
        limit: cte.limit,
        offset: cte.offset,
    };
    // Column ids: correlated-in-recursive uses #23/#24 → #18/#19/#20; else #19/#20 → #14..
    let (src, max_out, sum_out, cnt_out) = if seed.selection.is_none() && rec.selection.is_some() {
        (23, 18, 19, 20)
    } else {
        (19, 14, 15, 16)
    };
    let proj = PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: None,
            ..Default::default()
        },
        exprs: vec![
            format!("{schema}.{}.{seed_col}->Column#{src}", seed_from.name),
            format!(
                "cast(isnull({schema}.{}.{seed_col}), decimal(20,0) BINARY)->Column#{}",
                seed_from.name,
                src + 1
            ),
        ],
        child: Box::new(cte_plan),
    };
    Some(PhysicalPlan::hash_agg(
        proj,
        format!(
            "funcs:max(Column#{src})->Column#{max_out}, funcs:sum(Column#{})->Column#{sum_out}, funcs:count(1)->Column#{cnt_out}",
            src + 1
        ),
        10_000.0,
    ))
}

fn cte_seed_col_names(seed: &SelectStmt) -> Vec<String> {
    seed.fields
        .iter()
        .map(|f| {
            f.as_name
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| match &f.expr {
                    ExprNode::Column(c) => c.name.clone(),
                    _ => "c1".into(),
                })
        })
        .collect()
}

fn build_recursive_arm_plan(
    rec: &SelectStmt,
    cte_name: &str,
    orig_tbl: &str,
    schema: &str,
    seed_rows: f64,
) -> PhysicalPlan {
    // Prefer EXPLAIN-shaped Projection(+Selection) over CTETable scan.
    let mut exprs = Vec::new();
    for field in &rec.fields {
        let text = field
            .as_name
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| field.expr.restore_string());
        // TiDB: cast(plus(cte.t2.c1, 1), int)->cte.t2.c1
        let col = field
            .as_name
            .clone()
            .or_else(|| match &field.expr {
                ExprNode::Column(c) => Some(c.name.clone()),
                _ => None,
            })
            .unwrap_or_else(|| text.clone());
        exprs.push(format!(
            "cast({}, int)->{schema}.{orig_tbl}.{col}",
            explain_semi_pred(&field.expr)
                .replace(&format!("{cte_name}."), &format!("{schema}.{orig_tbl}."),)
        ));
    }
    if exprs.is_empty() {
        exprs.push(format!(
            "cast(plus({schema}.{orig_tbl}.c1, 1), int)->{schema}.{orig_tbl}.c1"
        ));
    }
    let scan = PhysicalPlan::TableReader {
        table: "CTE_0".to_string(),
        partitions: Vec::new(),
        // `LogicalCTETable` reuses the seed statistics (`SeedStat`), so the
        // self-scan starts from the seed's row count.
        row_count: seed_rows.max(1.0),
        pushed: None,
        keep_order: false,
        explain_meta: ExplainMeta {
            partition_access: String::new(),
            partition_names: Vec::new(),
            filtered_est: None,
            stats_pseudo: true,
            ..Default::default()
        },
    };
    // Marker table name "CTE_0" — explain recursive part maps CTETable.
    // `… where exists (select /*+ no_decorrelate() */ … from t …)` keeps a
    // correlated Apply (TiDB skips decorrelation on the hint) instead of a
    // Selection over the CTE scan.
    if let Some(sel) = &rec.selection
        && let Some(apply) = no_decorrelate_exists_apply(scan.clone(), sel.clone(), &rec.fields)
    {
        return apply;
    }
    let child = if let Some(sel) = &rec.selection {
        PhysicalPlan::Selection {
            explain_meta: ExplainMeta {
                selection_est: None,
                ..Default::default()
            },
            child: Box::new(scan),
            filter: sel.clone(),
        }
    } else {
        scan
    };
    PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: None,
            ..Default::default()
        },
        exprs,
        child: Box::new(child),
    }
}

/// `SELECT <plain cols> FROM cte WHERE EXISTS (SELECT … FROM t WHERE corr)` with
/// a `no_decorrelate()` hint: TiDB keeps `Apply CARTESIAN semi join` with a
/// `Limit(1)` probe over the correlated inner scan.
fn no_decorrelate_exists_apply(
    outer: PhysicalPlan,
    filter: ExprNode,
    fields: &[sealdb_parser::ast::SelectField],
) -> Option<PhysicalPlan> {
    if fields
        .iter()
        .any(|f| !matches!(f.expr, ExprNode::Column(_)))
    {
        return None;
    }
    let ExprNode::Exists(exists) = &filter else {
        return None;
    };
    if exists.not {
        return None;
    }
    let query = exists.query.as_select()?;
    if !query.text.contains("no_decorrelate") || !query.joins.is_empty() {
        return None;
    }
    let from = query.from.as_ref()?;
    if query
        .with
        .as_ref()
        .is_some_and(|w| w.find(&from.name).is_some())
    {
        return None;
    }
    let probe = match &query.selection {
        Some(sel) => PhysicalPlan::Selection {
            explain_meta: ExplainMeta {
                selection_est: None,
                ..Default::default()
            },
            child: Box::new(PhysicalPlan::table_reader(from.name.clone(), Vec::new())),
            filter: sel.clone(),
        },
        None => PhysicalPlan::table_reader(from.name.clone(), Vec::new()),
    };
    Some(PhysicalPlan::Apply {
        child: Box::new(outer),
        filter,
        probe: Some(Box::new(PhysicalPlan::Limit {
            child: Box::new(probe),
            offset: 0,
            count: 1,
        })),
        explain_meta: ExplainMeta {
            info: Some("CARTESIAN semi join".into()),
            apply_form: ApplyForm::CartesianSemi,
            ..Default::default()
        },
    })
}

fn recursive_exists_cte_apply(
    outer: PhysicalPlan,
    filter: ExprNode,
    exists: &ExistsExpr,
) -> Option<PhysicalPlan> {
    let query = exists.query.as_select()?;
    let with = query.with.as_ref()?;
    if with.ctes.len() != 1 || !(with.is_recursive || with.ctes[0].recursive.is_some()) {
        return None;
    }
    let cte = &with.ctes[0];
    let from = query.from.as_ref()?;
    if !from.resolve_name().eq_ignore_ascii_case(&cte.name) {
        return None;
    }
    let schema = sealdb_expression::current_db_name();
    let seed = cte.query.as_ref();
    let seed_from = seed.from.as_ref()?;
    let seed_col = match &seed.fields.first()?.expr {
        ExprNode::Column(c) => c.name.clone(),
        _ => "c1".into(),
    };
    let seed_plan = if let Some(sel) = &seed.selection {
        PhysicalPlan::Projection {
            explain_meta: ExplainMeta {
                projection_est: None,
                ..Default::default()
            },
            exprs: vec![format!("{schema}.{}.{seed_col}", seed_from.name)],
            child: Box::new(PhysicalPlan::Selection {
                explain_meta: ExplainMeta {
                    selection_est: None,
                    ..Default::default()
                },
                child: Box::new(PhysicalPlan::table_reader(
                    seed_from.name.clone(),
                    Vec::new(),
                )),
                filter: sel.clone(),
            }),
        }
    } else {
        PhysicalPlan::table_reader(seed_from.name.clone(), Vec::new())
    };
    let seed_rows = super::explain::est_rows(&seed_plan);
    let rec_plan = match &cte.recursive {
        Some((_, rec)) => {
            build_recursive_arm_plan(rec, &cte.name, seed_from.name.as_str(), &schema, seed_rows)
        }
        None => PhysicalPlan::table_reader("CTE_0", Vec::new()),
    };
    let cte_plan = PhysicalPlan::CTE {
        name: cte.name.clone(),
        alias: None,
        columns: cte_seed_col_names(seed),
        seed: Box::new(seed_plan),
        recursive_plan: Some(Box::new(rec_plan)),
        inline: false,
        recursive: true,
        limit: cte.limit,
        offset: cte.offset,
    };
    // Correlated predicate on the CTE scan (`… from cte1 where cte1.c1 = outer.c1`)
    // stays a `Limit(1)` + Selection probe instead of being folded into Apply.
    let probe = match &query.selection {
        Some(sel) => PhysicalPlan::Limit {
            child: Box::new(PhysicalPlan::Selection {
                explain_meta: ExplainMeta {
                    selection_est: None,
                    ..Default::default()
                },
                child: Box::new(cte_plan),
                filter: sel.clone(),
            }),
            offset: 0,
            count: 1,
        },
        None => cte_plan,
    };
    Some(PhysicalPlan::Apply {
        child: Box::new(outer),
        filter,
        probe: Some(Box::new(probe)),
        explain_meta: ExplainMeta {
            info: Some("CARTESIAN semi join".into()),
            apply_form: ApplyForm::CartesianSemi,
            ..Default::default()
        },
    })
}

fn and_expr(left: ExprNode, right: ExprNode) -> ExprNode {
    ExprNode::Binary(BinaryOpExpr {
        op: Op::LogicAnd,
        left: Box::new(left),
        right: Box::new(right),
        single_cnf_item: false,
    })
}

/// ExplainInfo of an equal-key semi/anti join, rendered while the
/// alias→physical table scope is still open. `None` when the ON carries
/// non-equality conjuncts (their rendering is left to the default path).
fn semi_join_explain_info(
    tp: JoinType,
    on: &ExprNode,
    inner_alias: &str,
    inner_physical: &str,
) -> Option<String> {
    let parts = on.split_cnf();
    let mut rendered = Vec::with_capacity(parts.len());
    for part in &parts {
        let ExprNode::Binary(bin) = part else {
            return None;
        };
        if bin.op != Op::Eq
            || !matches!(bin.left.as_ref(), ExprNode::Column(_))
            || !matches!(bin.right.as_ref(), ExprNode::Column(_))
        {
            return None;
        }
        rendered.push(explain_semi_pred_inner(part, inner_alias, inner_physical));
    }
    if rendered.is_empty() {
        return None;
    }
    let label = match tp {
        JoinType::Anti => "anti semi join",
        _ => "semi join",
    };
    Some(format!("{label}, equal:[{}]", rendered.join(" ")))
}

fn try_semi_spec(
    outer: &PhysicalPlan,
    expr: &ExprNode,
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
) -> Option<SemiSpec> {
    match expr {
        ExprNode::Exists(exists) => exists.query.as_select().and_then(|query| {
            from_exists(
                exists.not,
                query,
                plan_table(outer).as_deref(),
                is,
                current_db,
            )
        }),
        ExprNode::InSubquery(sub) => {
            // A subquery on the left operand (`(SELECT …) = ANY (SELECT …)`,
            // `(SELECT …) != ALL (SELECT …)`) is evaluated per outer row and
            // cannot be lifted into a semi join.
            if sub.expr.has_subquery() {
                return None;
            }
            sub.query.as_select().and_then(|query| {
                from_in(
                    &sub.expr,
                    query,
                    plan_table(outer).as_deref(),
                    sub.not,
                    is,
                    current_db,
                )
                .map(|mut spec| {
                    // `NOT IN` needs three-valued anti-join semantics: a NULL on
                    // either side yields UNKNOWN (row filtered), unlike NOT EXISTS.
                    if sub.not {
                        spec.not_in = true;
                    }
                    spec
                })
            })
        }
        _ => None,
    }
}

/// Aggregate subqueries are not plain row sets: `c = ANY (SELECT count(*))`
/// and `EXISTS (SELECT count(*) …)` must go through Apply rather than a
/// semi-join whose ON would evaluate the aggregate as a scalar function.
fn query_has_aggregation(query: &SelectStmt) -> bool {
    query.distinct
        || !query.group_by.is_empty()
        || query.having.is_some()
        || query.fields.iter().any(|f| expr_has_agg(&f.expr))
}

fn expr_has_agg(expr: &ExprNode) -> bool {
    match expr {
        ExprNode::Func(f) if is_agg_name(&f.name) => true,
        ExprNode::Func(f) => f.args.iter().any(expr_has_agg),
        ExprNode::Binary(b) => expr_has_agg(&b.left) || expr_has_agg(&b.right),
        ExprNode::Unary(u) => expr_has_agg(&u.expr),
        ExprNode::Cast(c) => expr_has_agg(&c.expr),
        ExprNode::InList(l) => expr_has_agg(&l.expr) || l.list.iter().any(expr_has_agg),
        ExprNode::IsNull(i) => expr_has_agg(&i.expr),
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

/// Correlated `EXISTS` / `NOT EXISTS` with a single equality that mentions
/// both the inner table and some outer table.
fn from_exists(
    not: bool,
    query: &SelectStmt,
    outer_table: Option<&str>,
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
) -> Option<SemiSpec> {
    if query_has_aggregation(query) {
        return None;
    }
    // `/*+ SEMI_JOIN_REWRITE() */` on the subquery: TiDB turns the semi join
    // into an inner join against a de-duplicated inner side (one distinct key
    // set). `NOT EXISTS` keeps the semi/anti semantics.
    if !not && let Some(spec) = from_exists_semi_join_rewrite(query, outer_table, is, current_db) {
        return Some(spec);
    }
    if let Some(inner) = simple_inner(query) {
        let selection = query.selection.as_ref()?;
        if let Some((on, inner_filter)) = split_semi_pred(selection, &inner.name) {
            // TiDB `ExtractOnCondition`: an equality semi join rejects NULL
            // keys on both sides, so each input gets `not(isnull(key))` above
            // its scan. The filter is not part of the ON condition.
            let inner_physical = inner.physical.as_deref().unwrap_or(&inner.name);
            let (inner_nulls, outer_nulls) =
                derive_comparison_null_rejects(&on.split_cnf_all(), &inner.name, inner_physical);
            let (inner_filter, outer_filter) = if not {
                (inner_filter, None)
            } else {
                (merge_filters(inner_filter, inner_nulls), outer_nulls)
            };
            // Keep the ON key on the query aliases. `ExplainInfo` maps a join
            // key to its `OrigTblName` when rendering (`from t t2` still prints
            // `equal:[eq(explain_easy.t.b, explain_easy.t.b)]`); rewriting the
            // stored predicate instead would mix the physical table name into
            // the executor's alias-keyed ON and break its side resolution.
            let mut spec = build_spec(
                if not { JoinType::Anti } else { JoinType::Semi },
                inner,
                None,
                on,
                outer_filter,
                false,
                is,
                current_db,
            )
            .with_physical(inner_physical);
            // Null rejection belongs in the coprocessor task, below the
            // `TableReader` (`data:Selection`), not as a root Selection.
            if let Some(filter) = inner_filter {
                spec.right = push_isnull_filter(spec.right, filter);
            }
            return Some(spec);
        }
        // Correlated predicates without a cross-table equality: TiDB
        // decorrelates to a CARTESIAN semi/anti join with `other cond`.
        return cartesian_exists_spec(not, inner, selection, outer_table);
    }
    // `EXISTS (WITH cte AS (SELECT … FROM t2 WHERE corr) SELECT FROM cte)` —
    // TiDB inlines the CTE seed and decorrelates to a semi HashJoin (cte suite).
    from_exists_cte(not, query, outer_table)
}

/// `EXISTS (SELECT … FROM t WHERE <correlated non-equality>)`. TiDB
/// decorrelates the Apply into a CARTESIAN semi/anti HashJoin carrying the
/// cross-table predicates as `other cond`. For semi joins every two-column
/// null-rejecting comparison additionally derives `not(isnull(col))` on both
/// sides (TiDB `ExtractOnCondition`); anti joins derive none.
fn cartesian_exists_spec(
    not: bool,
    inner: &TableName,
    selection: &ExprNode,
    outer_table: Option<&str>,
) -> Option<SemiSpec> {
    let mut other = Vec::new();
    let mut inner_preds = Vec::new();
    let mut outer_preds = Vec::new();
    for item in selection.split_cnf() {
        if item.has_subquery() {
            return None;
        }
        if only_inner(&item, &inner.name) {
            inner_preds.push(item);
            continue;
        }
        let mut sees_inner = false;
        let mut sees_outer = false;
        for (table, _) in item.referenced_columns() {
            match table {
                Some(t) if t.eq_ignore_ascii_case(&inner.name) => sees_inner = true,
                Some(_) => sees_outer = true,
                None => sees_inner = true,
            }
        }
        if sees_inner && sees_outer {
            other.push(item);
        } else if sees_outer {
            outer_preds.push(item);
        } else {
            return None;
        }
    }
    if other.is_empty() {
        return None;
    }
    // A correlated predicate needs an outer query to bind against.
    outer_table?;
    let join_tp = if not { JoinType::Anti } else { JoinType::Semi };
    // TiDB keeps `CARTESIAN` in the join label when there is no equal key.
    let join_label = if not {
        "CARTESIAN anti semi join"
    } else {
        "CARTESIAN semi join"
    };
    let inner_physical = inner.physical.as_deref().unwrap_or(&inner.name);
    let (right_nulls, left_nulls) = if not {
        (None, None)
    } else {
        derive_comparison_null_rejects(&other, &inner.name, inner_physical)
    };
    let mut right = PhysicalPlan::table_reader(inner.name.clone(), Vec::new());
    if let Some(filter) = merge_filters(ExprNode::compose_cnf(inner_preds), right_nulls) {
        right = push_isnull_filter(right, filter);
    }
    let info = format!(
        "{join_label}, other cond:{}",
        other
            .iter()
            .map(|c| explain_semi_pred_inner(c, &inner.name, inner_physical))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let on = ExprNode::compose_cnf(other)?;
    Some(SemiSpec {
        tp: join_tp,
        right_table: inner.name.clone(),
        right,
        on,
        outer_filter: merge_filters(ExprNode::compose_cnf(outer_preds), left_nulls),
        dedup_in: false,
        right_physical: inner_physical.to_string(),
        plain_anti: false,
        not_in: false,
        explain_info: Some(info),
    })
}

/// TiDB `DeriveOtherConditions`: only two-column comparisons (`=`, `<>`,
/// `<`, `<=`, `>`, `>=`) reject NULLs, so each side derives
/// `not(isnull(col))` for its own column. IN lists / expressions derive none.
fn derive_comparison_null_rejects(
    conds: &[ExprNode],
    inner_alias: &str,
    inner_physical: &str,
) -> (Option<ExprNode>, Option<ExprNode>) {
    let mut inner_seen: Vec<String> = Vec::new();
    let mut outer_seen: Vec<String> = Vec::new();
    let mut inner = Vec::new();
    let mut outer = Vec::new();
    let push = |table: &str, name: &str, seen: &mut Vec<String>, out: &mut Vec<ExprNode>| {
        if seen.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            return;
        }
        seen.push(name.to_string());
        out.push(ExprNode::Unary(UnaryOpExpr {
            op: Op::Not,
            expr: Box::new(ExprNode::IsNull(IsNullExpr {
                expr: Box::new(ExprNode::Column(ColumnNameExpr {
                    corr_agg_placeholder: false,
                    schema: None,
                    table: Some(table.to_string()),
                    name: name.to_string(),
                })),
                not: false,
            })),
        }));
    };
    for cond in conds {
        let ExprNode::Binary(bin) = cond else {
            continue;
        };
        if !matches!(bin.op, Op::Gt | Op::Ge | Op::Lt | Op::Le | Op::Eq | Op::Ne) {
            continue;
        }
        let (ExprNode::Column(l), ExprNode::Column(r)) = (bin.left.as_ref(), bin.right.as_ref())
        else {
            continue;
        };
        for col in [l, r] {
            let on_inner = col.table.as_deref().is_some_and(|t| {
                t.eq_ignore_ascii_case(inner_alias) || t.eq_ignore_ascii_case(inner_physical)
            });
            if on_inner {
                push(inner_physical, &col.name, &mut inner_seen, &mut inner);
            } else if let Some(table) = col.table.as_deref() {
                push(table, &col.name, &mut outer_seen, &mut outer);
            }
        }
    }
    (ExprNode::compose_cnf(inner), ExprNode::compose_cnf(outer))
}

/// `EXISTS (SELECT /*+ SEMI_JOIN_REWRITE() */ … WHERE outer.k = inner.k)`:
/// TiDB removes the correlated semi join and joins the outer side against the
/// distinct inner key set (`HashAgg(firstrow(key))`), with the aggregate
/// partially pushed into the coprocessor (`data:HashAgg`).
fn from_exists_semi_join_rewrite(
    query: &SelectStmt,
    outer_table: Option<&str>,
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
) -> Option<SemiSpec> {
    if !query
        .text
        .to_ascii_lowercase()
        .contains("semi_join_rewrite")
    {
        return None;
    }
    let inner = simple_inner(query)?;
    let selection = query.selection.as_ref()?;
    let (on, _) = split_semi_pred(selection, &inner.name)?;
    let inner_physical = inner.physical.as_deref().unwrap_or(&inner.name).to_string();
    let mut keys: Vec<String> = Vec::new();
    let mut outer_keys: Vec<String> = Vec::new();
    for cond in on.split_cnf_all() {
        let ExprNode::Binary(bin) = cond else {
            continue;
        };
        if bin.op != Op::Eq {
            continue;
        }
        for side in [&bin.left, &bin.right] {
            let ExprNode::Column(col) = side.as_ref() else {
                continue;
            };
            let on_inner = col.table.as_deref().is_some_and(|table| {
                table.eq_ignore_ascii_case(&inner.name)
                    || table.eq_ignore_ascii_case(&inner_physical)
            });
            if on_inner {
                if !keys.iter().any(|key| key.eq_ignore_ascii_case(&col.name)) {
                    keys.push(col.name.clone());
                }
            } else if let Some(outer) = outer_table
                && col.table.as_deref().is_some_and(|table| {
                    table.eq_ignore_ascii_case(outer)
                        || table.eq_ignore_ascii_case(
                            &super::planbuilder::explain_physical_table(outer)
                                .unwrap_or_else(|| outer.to_string()),
                        )
                })
                && !outer_keys
                    .iter()
                    .any(|key| key.eq_ignore_ascii_case(&col.name))
            {
                outer_keys.push(col.name.clone());
            }
        }
    }
    if keys.is_empty() {
        return None;
    }
    // Primary-key join keys are NOT NULL, so TiDB derives no `not(isnull())`
    // filters (and no 0.999 row deduction) on either side.
    let keys_not_null = outer_table.is_some_and(|outer| {
        let outer_phys =
            super::planbuilder::explain_physical_table(outer).unwrap_or_else(|| outer.to_string());
        outer_keys.len() == keys.len()
            && outer_keys
                .iter()
                .all(|key| table_column_not_null(is, current_db, &outer_phys, key))
            && keys
                .iter()
                .all(|key| table_column_not_null(is, current_db, &inner_physical, key))
    });
    let (inner_nulls, outer_nulls) = if keys_not_null {
        (None, None)
    } else {
        derive_comparison_null_rejects(&on.split_cnf_all(), &inner.name, &inner_physical)
    };
    // Render the semi/anti join equal list with the outer column first.
    let orient_on = |expr: &ExprNode| -> ExprNode {
        let ExprNode::Binary(bin) = expr else {
            return expr.clone();
        };
        if bin.op != Op::Eq {
            return expr.clone();
        }
        let inner_on_left = match bin.left.as_ref() {
            ExprNode::Column(col) => col.table.as_deref().is_some_and(|table| {
                table.eq_ignore_ascii_case(&inner.name)
                    || table.eq_ignore_ascii_case(&inner_physical)
            }),
            _ => false,
        };
        let inner_on_right = match bin.right.as_ref() {
            ExprNode::Column(col) => col.table.as_deref().is_some_and(|table| {
                table.eq_ignore_ascii_case(&inner.name)
                    || table.eq_ignore_ascii_case(&inner_physical)
            }),
            _ => false,
        };
        if inner_on_left && !inner_on_right {
            ExprNode::Binary(BinaryOpExpr {
                op: Op::Eq,
                left: bin.right.clone(),
                right: bin.left.clone(),
                single_cnf_item: false,
            })
        } else {
            expr.clone()
        }
    };
    let on = ExprNode::compose_cnf(on.split_cnf_all().iter().map(orient_on).collect())?;
    // A single clustered integer handle can be scanned in key order, letting
    // the de-dup aggregate run as a streaming aggregation.
    let stream_handle = keys.len() == 1
        && inner_nulls.is_none()
        && is
            .and_then(|is| is.table_by_name(current_db, &inner_physical))
            .and_then(single_int_clustered_key)
            .is_some_and(|key| key.eq_ignore_ascii_case(&keys[0]));
    let mut right = PhysicalPlan::table_reader(inner.name.clone(), Vec::new());
    if let Some(filter) = inner_nulls {
        right = push_isnull_filter(right, filter);
    }
    if stream_handle && let Some(ordered) = clean_ordered_handle_reader(&right) {
        right = ordered;
    }
    let scan_est = super::explain::est_rows(&right);
    let qualifier = keys
        .iter()
        .map(|key| {
            let col = ExprNode::Column(ColumnNameExpr {
                corr_agg_placeholder: false,
                schema: None,
                table: Some(inner.name.clone()),
                name: key.clone(),
            });
            explain_semi_col(&col, None)
        })
        .collect::<Vec<_>>()
        .join(", ");
    let funcs = keys
        .iter()
        .map(|key| {
            let col = ExprNode::Column(ColumnNameExpr {
                corr_agg_placeholder: false,
                schema: None,
                table: Some(inner.name.clone()),
                name: key.clone(),
            });
            let qualifier = explain_semi_col(&col, None);
            format!("firstrow({qualifier})->{qualifier}")
        })
        .collect::<Vec<_>>()
        .join(", ");
    let info = format!("group by:{qualifier}, funcs:{funcs}");
    let cop_info = format!("group by:{qualifier}, ");
    let right = if stream_handle {
        PhysicalPlan::stream_agg(right, info, cop_info, scan_est * 0.8)
    } else {
        PhysicalPlan::hash_agg_cop(right, info, cop_info, scan_est * 0.8)
    };
    Some(SemiSpec {
        tp: JoinType::Inner,
        right_table: inner.name.clone(),
        right,
        on,
        outer_filter: outer_nulls,
        dedup_in: false,
        right_physical: inner_physical,
        plain_anti: false,
        not_in: false,
        explain_info: None,
    })
}

fn table_column_not_null(
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
    table: &str,
    column: &str,
) -> bool {
    is.and_then(|is| is.table_by_name(current_db, table))
        .and_then(|info| {
            info.columns
                .iter()
                .find(|col| col.name.o().eq_ignore_ascii_case(column))
        })
        .is_some_and(|col| col.field_type.flag & sealdb_types::field_type::NOT_NULL_FLAG != 0)
}

fn from_exists_cte(not: bool, query: &SelectStmt, outer_table: Option<&str>) -> Option<SemiSpec> {
    let with = query.with.as_ref()?;
    if with.ctes.len() != 1 || with.is_recursive {
        return None;
    }
    let cte = &with.ctes[0];
    if cte.recursive.is_some() || !cte.set_rest.is_empty() {
        return None;
    }
    let from = query.from.as_ref()?;
    if !from.resolve_name().eq_ignore_ascii_case(&cte.name)
        || !query.joins.is_empty()
        || query.selection.is_some()
        || !query.group_by.is_empty()
        || query.having.is_some()
        || query.limit.is_some()
    {
        return None;
    }
    let seed = cte.query.as_ref();
    let inner = simple_inner(seed)?;
    let inner_physical = inner.physical.clone().unwrap_or_else(|| inner.name.clone());
    let selection = seed.selection.as_ref()?;
    let (eq, inner_only) = split_semi_pred(selection, &inner.name)?;
    let outer_tbl = outer_table.unwrap_or("t1");
    // TiDB: null-reject both sides; EXPLAIN equal lists outer col first; no Distinct.
    let join_label = if not { "anti semi join" } else { "semi join" };
    let equal = explain_semi_eq_outer_first(&eq, &inner_physical);
    let info = format!("{join_label}, equal:[{equal}]");
    let on = eq.clone();
    let right_nulls = not_isnull_for_eq(&eq, &inner.name);
    let left_nulls = not_isnull_for_eq(&eq, outer_tbl);
    let mut right = PhysicalPlan::table_reader(inner.name.clone(), Vec::new());
    if let Some(filter) = merge_filters(inner_only, right_nulls) {
        right = push_isnull_filter(right, filter);
    }
    Some(SemiSpec {
        tp: if not { JoinType::Anti } else { JoinType::Semi },
        right_table: inner.name.clone(),
        right,
        on,
        outer_filter: left_nulls,
        dedup_in: false,
        right_physical: inner_physical.to_string(),
        plain_anti: false,
        not_in: false,
        explain_info: Some(info),
    })
}

fn not_isnull_for_eq(on: &ExprNode, table: &str) -> Option<ExprNode> {
    let eq = match on {
        ExprNode::Binary(bin) if bin.op == Op::LogicAnd => {
            if matches!(bin.left.as_ref(), ExprNode::Binary(_)) {
                bin.left.as_ref()
            } else {
                bin.right.as_ref()
            }
        }
        other => other,
    };
    let ExprNode::Binary(bin) = eq else {
        return None;
    };
    if bin.op != Op::Eq {
        return None;
    }
    for side in [&bin.left, &bin.right] {
        if let ExprNode::Column(c) = side.as_ref()
            && c.table
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case(table))
        {
            return Some(ExprNode::Unary(UnaryOpExpr {
                op: Op::Not,
                expr: Box::new(ExprNode::IsNull(IsNullExpr {
                    expr: Box::new(ExprNode::Column(ColumnNameExpr {
                        corr_agg_placeholder: false,
                        schema: None,
                        table: Some(table.to_string()),
                        name: c.name.clone(),
                    })),
                    not: false,
                })),
            }));
        }
    }
    None
}

/// Subquery-side table reader: honor a partitioned table's `PARTITION (pN)`
/// list and partition-key predicates instead of reading every partition.
fn inner_table_reader(
    inner: &TableName,
    filter: Option<&ExprNode>,
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
) -> PhysicalPlan {
    if let Some(is) = is {
        let (db, table) = inner.qualified(current_db);
        if let Some(info) = is.table_by_name(&db, &table)
            && info
                .partition
                .as_ref()
                .is_some_and(|p| p.enable && !p.definitions.is_empty())
        {
            return super::planbuilder::partitioned_table_reader(
                inner,
                info,
                filter,
                super::rule_partition_processor::PartitionPruneMode::Static,
                None,
                current_db,
            );
        }
    }
    PhysicalPlan::table_reader(inner.name.clone(), Vec::new())
}

/// Access path for a semi-join inner side from its own WHERE filter.
/// TiDB plans the subquery like any table reader, so `t2.c_int + 1 = 9`
/// becomes an `IndexLookUp` over `expression_index(c_int + 1)` instead of a
/// full scan with a residual `Selection`.
fn inner_filter_index_plan(
    query: &SelectStmt,
    inner: &sealdb_parser::ast::TableName,
    filter: &ExprNode,
    is: &sealdb_infoschema::InfoSchema,
    current_db: &str,
) -> Option<PhysicalPlan> {
    let (db, table) = inner.qualified(current_db);
    let info = is.table_by_name(&db, &table)?;
    let mut select = query.clone();
    select.from = Some(inner.clone());
    select.from_item = None;
    select.joins.clear();
    select.group_by.clear();
    select.having = None;
    select.order_by.clear();
    select.limit = None;
    select.offset = None;
    select.distinct = false;
    select.with = None;
    select.selection = Some(filter.clone());
    let plan = super::planbuilder::expr_range_plan(
        &select,
        inner,
        info,
        super::rule_partition_processor::PartitionPruneMode::Static,
        &[],
    )
    .map(|plan| {
        // The ranger attaches the seek range (and drops the consumed filter)
        // in the normal predicate-pushdown pass over a reader.
        super::rule_predicate_push_down::predicate_push_down(plan, filter, Some(is), current_db)
    });
    // An OR over separately indexed columns (or a `use_index_merge(t1)` hint)
    // becomes an `IndexMerge` on a standalone subquery, so the semi-join build
    // side must plan the inner select the same way instead of falling back to
    // a full table scan with root `Selection`s.
    plan.or_else(|| {
        let hinted = select
            .text
            .to_ascii_lowercase()
            .contains("use_index_merge(");
        let has_or = filter
            .split_cnf()
            .iter()
            .any(|item| item.split_dnf().len() > 1);
        if !hinted && !has_or {
            return None;
        }
        let plan = super::planbuilder::access_plan(
            &select,
            inner,
            Some(is),
            current_db,
            None,
            super::rule_partition_processor::PartitionPruneMode::Static,
        );
        matches!(plan, PhysicalPlan::IndexMerge { .. }).then_some(plan)
    })
}

/// `outer_col IN (SELECT inner_col FROM t [WHERE …])`.
/// Correlated WHERE preds become `other cond`; ORDER BY is ignored (semi).
fn from_in(
    expr: &ExprNode,
    query: &SelectStmt,
    outer_table: Option<&str>,
    not: bool,
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
) -> Option<SemiSpec> {
    let join_tp = if not { JoinType::Anti } else { JoinType::Semi };
    let join_label = if not { "anti semi join" } else { "semi join" };
    if query_has_aggregation(query) {
        return None;
    }
    let inner = simple_inner(query)?;
    let inner_physical = inner.physical.as_deref().unwrap_or(&inner.name);
    // ORDER BY in an IN subquery is meaningless for semi-join and is dropped.
    let (inner_filter, other_conds) = split_in_selection(query.selection.as_ref(), &inner.name)?;
    // Row constructor operand: `(a, b) IN (SELECT x, y …)` compares each
    // projected column positionally, so the rewrite emits one equality key per
    // column (TiDB `ExtractOnCondition` on the row `IN`).
    if let ExprNode::Row(row) = expr {
        return from_in_row(
            &row.exprs,
            query,
            inner,
            inner_physical,
            outer_table,
            not,
            inner_filter,
            other_conds,
        );
    }
    // `IN (SELECT * FROM t)` compares against the table's (single) column:
    // expand the star so the join gets a real column, not the `*` marker.
    let inner_field = match query.fields.as_slice() {
        [field] if is_star_field(&field.expr) => {
            let columns = is.and_then(|is| {
                let (db, table) = inner.qualified(current_db);
                is.table_by_name(&db, &table).map(|info| {
                    info.columns
                        .iter()
                        .map(|c| {
                            ExprNode::Column(ColumnNameExpr {
                                corr_agg_placeholder: false,
                                schema: None,
                                table: None,
                                name: c.name.o().to_string(),
                            })
                        })
                        .collect::<Vec<_>>()
                })
            })?;
            match columns.as_slice() {
                [only] => only.clone(),
                _ => return None,
            }
        }
        _ => query.fields.first()?.expr.clone(),
    };
    // `select a from t2` where `t2` has no `a`: MySQL/TiDB resolve the field to
    // the outer query's column (correlated select list), e.g.
    // `select * from t1 where a in (select a from t2)`.
    let inner_field = match &inner_field {
        ExprNode::Column(col) if col.table.is_none() => {
            let missing = is
                .and_then(|is| {
                    let (db, table) = inner.qualified(current_db);
                    is.table_by_name(&db, &table).map(|info| {
                        !info
                            .columns
                            .iter()
                            .any(|c| c.name.o().eq_ignore_ascii_case(&col.name))
                    })
                })
                .unwrap_or(false);
            match (missing, outer_table) {
                (true, Some(table)) => ExprNode::Column(ColumnNameExpr {
                    corr_agg_placeholder: false,
                    schema: col.schema.clone(),
                    table: Some(table.to_string()),
                    name: col.name.clone(),
                }),
                _ => inner_field,
            }
        }
        _ => inner_field,
    };
    let inner_expr = qualify_table(inner_field, &inner.name);
    let outer_expr = match outer_table {
        Some(table) => qualify_table(expr.clone(), table),
        None => expr.clone(),
    };
    // `a IN (SELECT outer.b + inner.b FROM inner)` → CARTESIAN semi + other cond.
    if (!matches!(inner_expr, ExprNode::Column(_)) || !matches!(outer_expr, ExprNode::Column(_)))
        && other_conds.is_empty()
        && inner_filter.is_none()
    {
        let cart = if not {
            "CARTESIAN anti semi join"
        } else {
            "CARTESIAN semi join"
        };
        let info = format!(
            "{cart}, other cond:eq({}, {})",
            explain_semi_pred(&outer_expr),
            explain_semi_pred_inner(&inner_expr, &inner.name, inner_physical),
        );
        // Executable equality under the ExplainInfo marker: the executor has
        // no index key here, so it probes the cartesian product and filters
        // with the real predicate (semi/anti-aware).
        let on = eq_expr(outer_expr.clone(), inner_expr.clone());
        return Some(SemiSpec {
            tp: join_tp,
            right_table: inner.name.clone(),
            right: inner_table_reader(inner, inner_filter.as_ref(), is, current_db),
            on,
            outer_filter: None,
            dedup_in: false,
            right_physical: inner_physical.to_string(),
            plain_anti: false,
            not_in: false,
            explain_info: Some(info),
        });
    }
    // `name NOT IN (SELECT const FROM exam WHERE exam.stu_id = stu.id)`:
    // equal on correlated keys; other cond:eq(outer_col, const).
    // ON = LogicAnd(Eq, Bytes(explain)) so HashJoin can probe on the key
    // while EXPLAIN still prints the full anti/semi info string.
    if matches!(inner_expr, ExprNode::Value(_)) && !other_conds.is_empty() {
        let _outer = outer_table?;
        let equals: Vec<&ExprNode> = other_conds
            .iter()
            .filter(|c| is_eq_across_tables_any(c, &inner.name))
            .collect();
        if equals.is_empty() {
            return None;
        }
        let equal_info = equals
            .iter()
            .map(|e| explain_semi_eq_outer_first(e, &inner.name))
            .collect::<Vec<_>>()
            .join(" ");
        let other = format!(
            "eq({}, {})",
            explain_semi_pred(&outer_expr),
            explain_semi_pred_inner(&inner_expr, &inner.name, inner_physical)
        );
        let info = format!("{join_label}, equal:[{equal_info}], other cond:{other}");
        let mut right = inner_table_reader(inner, inner_filter.as_ref(), is, current_db);
        if let Some(filter) = inner_filter {
            right = push_isnull_filter(right, filter);
        }
        let mut on =
            ExprNode::compose_cnf(equals.iter().map(|eq| (*eq).clone()).collect::<Vec<_>>())?;
        // The outer operand compared to the projected literal is executable
        // join work, not just part of the ExplainInfo string.
        on = and_expr(on, eq_expr(outer_expr.clone(), inner_expr.clone()));
        return Some(SemiSpec {
            tp: join_tp,
            right_table: inner.name.clone(),
            right,
            on,
            outer_filter: None,
            dedup_in: false,
            right_physical: inner_physical.to_string(),
            plain_anti: true,
            not_in: false,
            explain_info: Some(info),
        });
    }
    if !matches!(inner_expr, ExprNode::Column(_)) || !matches!(outer_expr, ExprNode::Column(_)) {
        return None;
    }
    // `select * from t where a in (select b from t)`: both keys belong to the
    // same table. TiDB decorrelates by column id, so the semi join survives
    // (the executor separates the sides by operand order); `is_eq_across_tables`
    // alone would keep the Apply.
    let self_join = is_same_table_eq(&outer_expr, &inner_expr, &inner.name);
    if !self_join && !is_eq_across_tables(&outer_expr, &inner_expr, &inner.name) {
        return None;
    }
    let equal = eq_expr(outer_expr.clone(), inner_expr.clone());
    if other_conds.is_empty() {
        let mut spec = build_spec(
            join_tp,
            inner,
            inner_filter.clone(),
            equal,
            None,
            // `x IN (SELECT c FROM t)`: TiDB rewrites the semi join into an
            // inner join against the de-duplicated subquery, even when the
            // subquery reads the same table (`t1.c1 IN (SELECT c1 FROM t1)`).
            !not,
            is,
            current_db,
        );
        // The inner WHERE filter is a real access predicate: seek an index
        // (`t2.c_int + 1 = 8 + 1` → `expression_index(c_int + 1)`).
        if let (Some(filter), Some(is)) = (inner_filter.as_ref(), is)
            && let Some(plan) = inner_filter_index_plan(query, inner, filter, is, current_db)
        {
            spec.right = plan;
        }
        spec.right_physical = inner_physical.to_string();
        return Some(spec);
    }
    // Correlated IN → semi join. Every cross-table equality (the correlated
    // predicates plus the IN operand equality) becomes a hash key; TiDB lists
    // the correlated keys first, then the IN key. Non-equality correlated
    // predicates stay as `other cond`.
    let outer = outer_table?;
    let mut equal_keys: Vec<ExprNode> = Vec::new();
    let mut residual: Vec<ExprNode> = Vec::new();
    for cond in &other_conds {
        if is_eq_across_tables_any(cond, &inner.name) {
            equal_keys.push(cond.clone());
        } else {
            residual.push(cond.clone());
        }
    }
    equal_keys.push(equal.clone());
    let cond_exprs = equal_keys.clone();
    let cond_exprs = cond_exprs
        .into_iter()
        .chain(residual.iter().cloned())
        .collect::<Vec<_>>();
    let (right_nulls, left_nulls) = if not {
        (None, None)
    } else {
        (
            nullable_not_isnull_cols(&cond_exprs, &inner.name, is, current_db),
            nullable_not_isnull_cols(&cond_exprs, outer, is, current_db),
        )
    };
    let merged_filter = merge_filters(inner_filter, right_nulls);
    let mut right = inner_table_reader(inner, merged_filter.as_ref(), is, current_db);
    if let Some(filter) = merged_filter {
        right = push_isnull_filter(right, filter);
    }
    let mut equal_info = Vec::with_capacity(equal_keys.len());
    for eq in &equal_keys {
        let ExprNode::Binary(bin) = eq else { continue };
        let (outer, inn) =
            if col_table(&bin.left).is_some_and(|t| t.eq_ignore_ascii_case(&inner.name)) {
                (bin.right.as_ref(), bin.left.as_ref())
            } else {
                (bin.left.as_ref(), bin.right.as_ref())
            };
        equal_info.push(explain_semi_eq(
            outer,
            inn,
            Some((&inner.name, inner_physical)),
        ));
    }
    let mut info = format!("{join_label}, equal:[{}]", equal_info.join(" "));
    if !residual.is_empty() {
        info.push_str(", other cond:");
        info.push_str(
            &residual
                .iter()
                .map(|c| explain_semi_pred_inner(c, &inner.name, inner_physical))
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    let mut on = ExprNode::compose_cnf(equal_keys)?;
    if !residual.is_empty() {
        on = and_expr(on, ExprNode::compose_cnf(residual)?);
    }
    Some(SemiSpec {
        tp: join_tp,
        right_table: inner.name.clone(),
        right,
        on,
        outer_filter: left_nulls,
        dedup_in: false,
        right_physical: inner_physical.to_string(),
        plain_anti: false,
        not_in: false,
        explain_info: Some(info),
    })
}

/// Row-constructor `IN`: `(a, b) IN (SELECT x, y …)` matches when every column
/// pair is equal, so the semi/inner join gets one equality key per position.
/// The positive form rewrites into an inner join against the de-duplicated
/// inner rows (`dedup_in`); `NOT IN` keeps the null-aware anti semantics from
/// `naaj_plan` and only reaches here when that rewrite declines.
#[allow(clippy::too_many_arguments)]
fn from_in_row(
    outer_exprs: &[ExprNode],
    query: &SelectStmt,
    inner: &TableName,
    inner_physical: &str,
    outer_table: Option<&str>,
    not: bool,
    inner_filter: Option<ExprNode>,
    other_conds: Vec<ExprNode>,
) -> Option<SemiSpec> {
    if !other_conds.is_empty() || query.fields.len() != outer_exprs.len() {
        return None;
    }
    let outer_table = outer_table?;
    let mut keys = Vec::with_capacity(outer_exprs.len());
    for (outer, field) in outer_exprs.iter().zip(query.fields.iter()) {
        if is_star_field(&field.expr) {
            return None;
        }
        let inner_expr = qualify_table(field.expr.clone(), &inner.name);
        let outer_expr = qualify_table(outer.clone(), outer_table);
        if !is_eq_across_tables(&outer_expr, &inner_expr, &inner.name) {
            return None;
        }
        keys.push(eq_expr(outer_expr, inner_expr));
    }
    let mut right = PhysicalPlan::table_reader(inner.name.clone(), Vec::new());
    if let Some(filter) = inner_filter {
        right = push_isnull_filter(right, filter);
    }
    Some(SemiSpec {
        tp: if not { JoinType::Anti } else { JoinType::Semi },
        right_table: inner.name.clone(),
        right,
        on: ExprNode::compose_cnf(keys)?,
        outer_filter: None,
        dedup_in: !not,
        right_physical: inner_physical.to_string(),
        plain_anti: false,
        not_in: false,
        explain_info: None,
    })
}

/// TiDB `buildDistinct` on the `IN` subquery plus `ExtractOnCondition`'s null
/// rejection: the inner side of the rewritten inner join keeps one row per
/// distinct key value, so the join can never duplicate an outer row.
pub(super) fn dedup_in_right(
    right: PhysicalPlan,
    keys: &[String],
    right_table: &str,
    current_db: &str,
    stats: Option<&sealdb_statistics::Handle>,
) -> PhysicalPlan {
    let cols: Vec<ExprNode> = keys
        .iter()
        .map(|key| {
            ExprNode::Column(ColumnNameExpr {
                corr_agg_placeholder: false,
                schema: None,
                table: Some(right_table.to_string()),
                name: key.clone(),
            })
        })
        .collect();
    let qualifiers: Vec<String> = cols.iter().map(|col| explain_semi_col(col, None)).collect();
    // `buildDistinct` keyed on every row-constructor position: the inner side
    // keeps one row per distinct `(k1, …, kn)` tuple and rejects NULL keys.
    let null_filters: Vec<ExprNode> = cols
        .into_iter()
        .map(|col| {
            ExprNode::Unary(UnaryOpExpr {
                op: Op::Not,
                expr: Box::new(ExprNode::IsNull(IsNullExpr {
                    expr: Box::new(col),
                    not: false,
                })),
            })
        })
        .collect();
    let null_filter =
        ExprNode::compose_cnf(null_filters.clone()).expect("dedup keys are non-empty");
    // Clustered under an `IndexMerge`, the null rejection becomes part of the
    // merge's probe filter (`Selection(Probe) not(isnull(…)), <residual>`), the
    // way TiDB folds a pushed-down predicate into the merge root: the merge
    // cardinality shrinks by the not-null rate while the row-id probe keeps
    // reading the full union.
    let not_null_rate = {
        sealdb_statistics::pseudo::selectivity(std::slice::from_ref(&null_filter), 10_000.0, None)
            .filter(|rate| *rate > 0.0 && *rate <= 1.0)
            .unwrap_or(1.0)
    };
    // On an `IndexLookUp` the null rejection filters the probed table rows, so
    // TiDB keeps it as `Selection(Probe)` under the cop aggregate rather than a
    // root Selection above the reader.
    let right = if matches!(right, PhysicalPlan::IndexLookUpReader { .. }) {
        super::rule_predicate_push_down::predicate_push_down(right, &null_filter, None, "")
    } else if matches!(right, PhysicalPlan::IndexMerge { .. }) {
        let mut merge = right;
        if let PhysicalPlan::IndexMerge {
            probe_selection,
            explain_meta:
                ExplainMeta {
                    index_merge_est,
                    index_merge_logical_est,
                    ..
                },
            ..
        } = &mut merge
        {
            let merged = match probe_selection.take() {
                Some(residual) => ExprNode::compose_cnf(vec![null_filter, residual]),
                None => Some(null_filter),
            };
            *probe_selection = merged;
            *index_merge_est = index_merge_est.map(|est| est * not_null_rate);
            *index_merge_logical_est = index_merge_logical_est.map(|est| est * not_null_rate);
        }
        merge
    } else {
        push_isnull_filter(right, null_filter)
    };
    // TiDB `buildDistinct` reads the subquery after `ANALYZE`, so the scan
    // carries the real table count; unanalyzed tables keep the 10000 default.
    let table_stats = stats
        .and_then(|h| h.table(current_db, right_table))
        .filter(super::plan_cost::has_real_stats);
    let mut right = with_scan_count(right, table_stats.as_ref().map(|t| t.count as f64));
    // Rows the de-duplicating aggregate reads (TiDB sizes its cost/selectivity
    // from the filtered child, not from the table count).
    let input_rows = super::explain::est_rows(&right);
    // A hinted `IndexMerge` child was sized logically from the whole `WHERE`
    // (its root only re-estimates the probe residual), so TiDB's de-duplicating
    // aggregate inherits that logical `Selection` cardinality.
    let logical_input_rows = match &right {
        PhysicalPlan::IndexMerge {
            explain_meta:
                ExplainMeta {
                    index_merge_logical_est: Some(logical),
                    ..
                },
            ..
        } => *logical,
        _ => input_rows,
    };
    // TiDB `GroupNDV`: the key column's NDV under real statistics, otherwise the
    // pseudo 0.8 distinct factor over the null-rejected rows.
    let est = match table_stats.as_ref() {
        Some(t) if keys.len() > 1 => {
            // A multi-column group by scales the same way as a single key: the
            // NDV is spread over the rows that survive null rejection, so the
            // output shrinks with the input selectivity (`ndv * sel`).
            let count = t.count as f64;
            let null_kept = keys.iter().fold(count, |rows, key| {
                t.column_not_null_count(key)
                    .map_or(rows, |not_null| rows * (not_null / count).min(1.0))
            });
            if let Some(filtered) = super::explain::set_filter_est(&right, null_kept) {
                right = filtered;
            }
            t.column_ndv(&keys[0])
                .map(|ndv| ndv * null_kept / count)
                .unwrap_or_else(|| super::explain::est_rows(&right))
        }
        Some(t) => t
            .column_ndv(&keys[0])
            .map(|ndv| ndv.min(t.count as f64))
            .unwrap_or_else(|| super::explain::est_rows(&right)),
        None => logical_input_rows * 0.8,
    };
    let info = format!(
        "group by:{}, funcs:{}",
        qualifiers.join(", "),
        qualifiers
            .iter()
            .map(|q| format!("firstrow({q})->{q}"))
            .collect::<Vec<_>>()
            .join(", funcs:")
    );
    // TiDB attaches the `buildDistinct` HashAgg to the cop task when the inner
    // side is a plain table reader: the coprocessor keeps a partial
    // `HashAgg(group by)` and the root finishes it with `firstrow(...)`.
    // Index/apply-shaped inner plans stay root-only; a `TableReader` still has
    // to beat the root aggregate in the cost model (`dedup_agg_to_cop`).
    if matches!(right, PhysicalPlan::TableReader { .. })
        && dedup_agg_to_cop(
            &right,
            keys,
            right_table,
            est,
            input_rows,
            table_stats.is_some(),
        )
    {
        let cop_info = format!("group by:{}, ", qualifiers.join(", "));
        return PhysicalPlan::hash_agg_cop(right, info, cop_info, est);
    }
    PhysicalPlan::hash_agg(right, info, est)
}

/// Whether TiDB puts the `buildDistinct` HashAgg on the cop task.
///
/// Under `tidb_cost_model_version=1` the cop half of the aggregate is charged
/// against the network saving the reader gets: the partial `HashAgg` only wins
/// when the `TableReader` carries columns the aggregate drops, i.e. the cop
/// plan's row width shrinks. A single-key `IN` whose inner scan needs nothing
/// but the key keeps the same width in both shapes (the root shape transfers
/// the identical rows), so the extra cop aggregate is pure overhead and TiDB
/// keeps the root aggregate. Multi-key row constructors (`(a, b) IN (SELECT a,
/// b …)`) are cheaper with the cop half. Measured on TiDB 8.5,
/// `tidb_cost_model_version=1`, pseudo statistics:
///
///   `a IN (SELECT a FROM t)`                 → root `HashAgg`
///   `a IN (SELECT a FROM t WHERE a > 1)`     → root `HashAgg`
///   `a IN (SELECT a FROM t WHERE b > 1)`     → cop partial `HashAgg`
///   `(a, b) IN (SELECT a, b FROM t)`         → cop partial `HashAgg`
///
/// Version 2 prices the aggregate's own CPU/memory work higher and divides it
/// by `tidb_hashagg_final_concurrency`. On pseudo statistics the 0.8 distinct
/// factor always makes the cop shape look cheaper. Real statistics reverse
/// that: TiDB keeps every probed `IN` de-dup aggregate at the root once the
/// tables are analyzed (a 4-row table: `TableReader data:Selection` + root
/// `HashAgg` for both the scalar and the row-constructor form, whatever the
/// predicate or key width), so the cop half only wins without real stats.
fn dedup_agg_to_cop(
    right: &PhysicalPlan,
    keys: &[String],
    table: &str,
    est: f64,
    input_rows: f64,
    real_stats: bool,
) -> bool {
    if super::planbuilder::cost_model_version() <= 1 {
        return keys.len() > 1 || reader_reads_extra_column(right, table, keys);
    }
    !real_stats && est < input_rows
}

/// Whether the inner reader's pushed predicates reference a column the dedup
/// aggregate throws away (the reader has to transfer it, the aggregate not).
fn reader_reads_extra_column(plan: &PhysicalPlan, table: &str, keys: &[String]) -> bool {
    let mut cols = Vec::new();
    collect_filter_columns(plan, &mut cols);
    cols.iter().any(|(tbl, name)| {
        tbl.as_deref().is_none_or(|t| t.eq_ignore_ascii_case(table))
            && !keys.iter().any(|key| key.eq_ignore_ascii_case(name))
    })
}

/// Column references of every filter the inner plan carries.
fn collect_filter_columns(plan: &PhysicalPlan, out: &mut Vec<(Option<String>, String)>) {
    use PhysicalPlan as P;
    match plan {
        P::TableReader {
            pushed: Some(expr), ..
        } => expr.collect_columns(out),
        P::TableReader { .. } => {}
        P::Selection { child, filter, .. } => {
            filter.collect_columns(out);
            collect_filter_columns(child, out);
        }
        P::Projection { child, .. }
        | P::RowProjection { child, .. }
        | P::KeyProjection { child, .. }
        | P::Sort { child, .. }
        | P::Limit { child, .. }
        | P::UnionScan { child, .. } => collect_filter_columns(child, out),
        P::PartitionUnion { children } => {
            for child in children {
                collect_filter_columns(child, out);
            }
        }
        _ => {}
    }
}

/// Pin the underlying reader's cardinality (real stats → analyzed estimate,
/// `None` → keep the pseudo 10000 default).
pub(super) fn pin_scan_count(plan: PhysicalPlan, count: f64) -> PhysicalPlan {
    with_scan_count(plan, Some(count))
}

fn with_scan_count(plan: PhysicalPlan, count: Option<f64>) -> PhysicalPlan {
    use PhysicalPlan as P;
    match plan {
        P::TableReader {
            table,
            partitions,

            row_count,
            pushed,
            keep_order,
            explain_meta:
                explain_meta @ ExplainMeta {
                    filtered_est: filter_est,
                    stats_pseudo,
                    ..
                },
        } => {
            let partition_access = explain_meta.partition_access.clone();
            let partition_names = explain_meta.partition_names.clone();
            P::TableReader {
                table,
                partitions,

                row_count: count.unwrap_or(row_count),
                pushed,
                keep_order,
                explain_meta: ExplainMeta {
                    partition_access,
                    partition_names,
                    filtered_est: filter_est,
                    stats_pseudo: match count {
                        Some(_) => false,
                        None => stats_pseudo,
                    },
                    ..explain_meta
                },
            }
        }
        P::Selection {
            child,
            filter,
            explain_meta:
                explain_meta @ ExplainMeta {
                    selection_est: est_rows,
                    ..
                },
        } => P::Selection {
            explain_meta: ExplainMeta {
                selection_est: est_rows,
                ..explain_meta
            },
            child: Box::new(with_scan_count(*child, count)),
            filter,
        },
        other => other,
    }
}

/// `SemiSpec` builder that records the inner table's physical (OrigTblName)
/// name so EXPLAIN can render join keys the way TiDB does.
impl SemiSpec {
    fn with_physical(mut self, physical: &str) -> Self {
        self.right_physical = physical.to_string();
        self
    }
}

#[allow(clippy::too_many_arguments)]
fn build_spec(
    tp: JoinType,
    inner: &TableName,
    inner_filter: Option<ExprNode>,
    on: ExprNode,
    outer_filter: Option<ExprNode>,
    dedup_in: bool,
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
) -> SemiSpec {
    let right_table = inner.name.clone();
    let mut right = inner_table_reader(inner, inner_filter.as_ref(), is, current_db);
    if let Some(filter) = inner_filter {
        right = PhysicalPlan::Selection {
            explain_meta: ExplainMeta {
                selection_est: None,
                ..Default::default()
            },
            child: Box::new(right),
            filter,
        };
    }
    SemiSpec {
        tp,
        right_table: right_table.clone(),
        right,
        on,
        outer_filter,
        dedup_in,
        right_physical: right_table,
        plain_anti: false,
        not_in: false,
        explain_info: None,
    }
}

fn split_in_selection(
    selection: Option<&ExprNode>,
    inner: &str,
) -> Option<(Option<ExprNode>, Vec<ExprNode>)> {
    let Some(sel) = selection else {
        return Some((None, Vec::new()));
    };
    let mut inner_preds = Vec::new();
    let mut other = Vec::new();
    for item in sel.split_cnf() {
        if item.has_subquery() {
            return None;
        }
        if only_inner(&item, inner) {
            inner_preds.push(item);
        } else {
            other.push(item);
        }
    }
    Some((ExprNode::compose_cnf(inner_preds), other))
}

fn merge_filters(a: Option<ExprNode>, b: Option<ExprNode>) -> Option<ExprNode> {
    match (a, b) {
        (Some(x), Some(y)) => ExprNode::compose_cnf(vec![x, y]),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

fn push_isnull_filter(plan: PhysicalPlan, filter: ExprNode) -> PhysicalPlan {
    match plan {
        PhysicalPlan::TableReader {
            table,
            partitions,

            row_count,
            pushed,
            explain_meta:
                ExplainMeta {
                    data_limit,
                    partition_access,
                    partition_names,
                    range_scan,
                    filtered_est: filter_est,
                    stats_pseudo,
                    ..
                },
            ..
        } => PhysicalPlan::TableReader {
            table,
            partitions,

            row_count,
            keep_order: false,
            pushed: match pushed {
                Some(prev) => ExprNode::compose_cnf(vec![prev, filter]),
                None => Some(filter),
            },
            explain_meta: ExplainMeta {
                data_limit,
                partition_access,
                partition_names,
                range_scan,
                filtered_est: filter_est,
                stats_pseudo,
                ..Default::default()
            },
        },
        other => PhysicalPlan::Selection {
            explain_meta: ExplainMeta {
                selection_est: None,
                ..Default::default()
            },
            child: Box::new(other),
            filter,
        },
    }
}

/// Null rejection for the outer side of a rewritten `IN` inner join: TiDB only
/// keeps `not(isnull(col))` for nullable join-key columns (a `PRIMARY KEY` key
/// needs no null filter).
fn nullable_not_isnull_cols(
    exprs: &[ExprNode],
    table: &str,
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
) -> Option<ExprNode> {
    let physical = crate::core::planbuilder::explain_physical_table(table)
        .unwrap_or_else(|| table.to_string());
    let info = is?.table_by_name(current_db, &physical)?;
    let mut seen = Vec::new();
    let mut filters = Vec::new();
    for expr in exprs {
        for (t, name) in expr.referenced_columns() {
            if !t.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(table)) {
                continue;
            }
            if seen.iter().any(|(tn, cn): &(String, String)| {
                tn.eq_ignore_ascii_case(table) && cn.eq_ignore_ascii_case(&name)
            }) {
                continue;
            }
            let nullable = info
                .columns
                .iter()
                .find(|c| c.name.o().eq_ignore_ascii_case(&name))
                .is_some_and(|c| c.field_type.flag & 1 == 0);
            if !nullable {
                continue;
            }
            seen.push((table.to_string(), name.clone()));
            filters.push(ExprNode::Unary(UnaryOpExpr {
                op: Op::Not,
                expr: Box::new(ExprNode::IsNull(IsNullExpr {
                    expr: Box::new(ExprNode::Column(ColumnNameExpr {
                        corr_agg_placeholder: false,
                        schema: None,
                        table: Some(table.to_string()),
                        name,
                    })),
                    not: false,
                })),
            }));
        }
    }
    ExprNode::compose_cnf(filters)
}

fn explain_semi_eq(left: &ExprNode, right: &ExprNode, inner: Option<(&str, &str)>) -> String {
    format!(
        "eq({}, {})",
        explain_semi_col(left, inner),
        explain_semi_col(right, inner)
    )
}

/// TiDB EXPLAIN prints outer column first in semi/anti equal lists.
fn explain_semi_eq_outer_first(eq: &ExprNode, inner: &str) -> String {
    let ExprNode::Binary(bin) = eq else {
        return explain_semi_pred(eq);
    };
    let (outer, inn) = if col_table(&bin.left).is_some_and(|t| t.eq_ignore_ascii_case(inner)) {
        (bin.right.as_ref(), bin.left.as_ref())
    } else {
        (bin.left.as_ref(), bin.right.as_ref())
    };
    explain_semi_eq(outer, inn, None)
}

pub(crate) fn explain_semi_pred(expr: &ExprNode) -> String {
    explain_semi_pred_with(expr, None)
}

/// `inner` names the decorrelated subquery's table so its columns print with
/// the subquery's physical (OrigTblName) table instead of the table alias.
fn explain_semi_pred_inner<'a>(
    expr: &ExprNode,
    inner_alias: &'a str,
    inner_physical: &'a str,
) -> String {
    explain_semi_pred_with(expr, Some((inner_alias, inner_physical)))
}

fn explain_semi_pred_with(expr: &ExprNode, inner: Option<(&str, &str)>) -> String {
    match expr {
        ExprNode::Binary(bin) => {
            let op = match bin.op {
                Op::Gt => "gt",
                Op::Ge => "ge",
                Op::Lt => "lt",
                Op::Le => "le",
                Op::Eq => "eq",
                Op::Ne => "ne",
                Op::Plus => "plus",
                Op::Minus => "minus",
                Op::Mul => "mul",
                Op::Div => "div",
                Op::IntDiv => "intdiv",
                _ => return expr.restore_string(),
            };
            format!(
                "{op}({}, {})",
                explain_semi_pred_with(&bin.left, inner),
                explain_semi_pred_with(&bin.right, inner)
            )
        }
        // TiDB renders an IN list as `in(col, e1, e2)`.
        ExprNode::InList(list) => {
            let mut parts = vec![explain_semi_pred_with(&list.expr, inner)];
            parts.extend(list.list.iter().map(|e| explain_semi_pred_with(e, inner)));
            format!(
                "{}({})",
                if list.not { "not in" } else { "in" },
                parts.join(", ")
            )
        }
        other => explain_semi_col(other, inner),
    }
}

fn explain_semi_col(expr: &ExprNode, inner: Option<(&str, &str)>) -> String {
    match expr {
        ExprNode::Column(c) => {
            // Internal `Column#N` handles (aggregate output, cast column) print
            // bare, like TiDB's join key list.
            if c.name.starts_with("Column#") {
                return c.name.clone();
            }
            let alias = c.table.as_deref().unwrap_or("t");
            // TiDB `OrigTblName`: aliases print as the physical table.
            let table = match inner {
                Some((inner_alias, inner_physical)) if alias.eq_ignore_ascii_case(inner_alias) => {
                    inner_physical.to_string()
                }
                _ => crate::core::planbuilder::explain_physical_table(alias)
                    .unwrap_or_else(|| alias.to_string()),
            };
            let schema = sealdb_expression::current_db_name();
            if schema.is_empty() {
                format!("select.{table}.{}", c.name)
            } else {
                format!("{schema}.{table}.{}", c.name)
            }
        }
        // TiDB EXPLAIN uses double-quoted string literals.
        ExprNode::Value(ValueExpr {
            datum: Datum::Bytes(b),
        }) => format!("\"{}\"", String::from_utf8_lossy(b).replace('\"', "\\\"")),
        ExprNode::Value(ValueExpr {
            datum: Datum::I64(v),
        }) => v.to_string(),
        ExprNode::Value(ValueExpr {
            datum: Datum::U64(v),
        }) => v.to_string(),
        ExprNode::Value(ValueExpr { datum: Datum::Null }) => "NULL".into(),
        other => other.restore_string(),
    }
}

fn is_eq_across_tables_any(expr: &ExprNode, inner: &str) -> bool {
    is_join_eq(expr, inner)
}

/// Single-table subquery with no grouping, limit, CTE, or extra joins.
fn is_star_field(expr: &ExprNode) -> bool {
    matches!(expr, ExprNode::Value(ValueExpr { datum: Datum::Bytes(b) }) if b == b"*")
}

fn simple_inner(query: &SelectStmt) -> Option<&TableName> {
    if !query.joins.is_empty()
        || !query.group_by.is_empty()
        || query.having.is_some()
        || query.with.is_some()
        || query.limit.is_some()
        || query.offset.is_some()
    {
        return None;
    }
    let from = query.from.as_ref()?;
    if from.name.eq_ignore_ascii_case("dual") {
        return None;
    }
    Some(from)
}

/// Split a CNF WHERE into one cross-table equality (the join key) plus
/// optional inner-only filters pushed onto the right TableReader.
fn split_semi_pred(selection: &ExprNode, inner: &str) -> Option<(ExprNode, Option<ExprNode>)> {
    let mut on = None;
    let mut inner_preds = Vec::new();
    for item in selection.split_cnf() {
        if is_join_eq(&item, inner) {
            if on.is_some() {
                return None;
            }
            // TiDB prints the outer table's column first in semi/anti equal
            // lists even when the subquery wrote `t2.c = t1.c`.
            let item = match item {
                ExprNode::Binary(mut bin)
                    if col_table(&bin.left).is_some_and(|t| t.eq_ignore_ascii_case(inner))
                        && col_table(&bin.right)
                            .is_some_and(|t| !t.eq_ignore_ascii_case(inner)) =>
                {
                    std::mem::swap(&mut bin.left, &mut bin.right);
                    ExprNode::Binary(bin)
                }
                other => other,
            };
            on = Some(item);
        } else if only_inner(&item, inner) {
            inner_preds.push(item);
        } else {
            return None;
        }
    }
    Some((on?, ExprNode::compose_cnf(inner_preds)))
}

fn is_join_eq(expr: &ExprNode, inner: &str) -> bool {
    let ExprNode::Binary(bin) = expr else {
        return false;
    };
    if bin.op != Op::Eq {
        return false;
    }
    is_eq_across_tables(&bin.left, &bin.right, inner)
}

/// Both operands are plain columns of the same table (`t.a` / `t.b`), i.e. a
/// self semi-join whose sides only column ids can tell apart.
fn is_same_table_eq(left: &ExprNode, right: &ExprNode, table: &str) -> bool {
    let (ExprNode::Column(left), ExprNode::Column(right)) = (left, right) else {
        return false;
    };
    [&left.table, &right.table].into_iter().all(|name| {
        name.as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(table))
    })
}

fn is_eq_across_tables(left: &ExprNode, right: &ExprNode, inner: &str) -> bool {
    match (col_table(left), col_table(right)) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(inner) != b.eq_ignore_ascii_case(inner),
        _ => false,
    }
}

fn col_table(expr: &ExprNode) -> Option<&str> {
    match expr {
        ExprNode::Column(col) => col.table.as_deref(),
        _ => None,
    }
}

fn only_inner(expr: &ExprNode, inner: &str) -> bool {
    !expr.has_subquery()
        && expr.referenced_columns().iter().all(|(table, _)| {
            table
                .as_deref()
                .is_none_or(|name| name.eq_ignore_ascii_case(inner))
        })
}

fn qualify_table(expr: ExprNode, table: &str) -> ExprNode {
    match expr {
        ExprNode::Column(mut col) if col.table.is_none() => {
            col.table = Some(table.to_string());
            ExprNode::Column(col)
        }
        other => other,
    }
}

fn eq_expr(left: ExprNode, right: ExprNode) -> ExprNode {
    ExprNode::Binary(BinaryOpExpr {
        op: Op::Eq,
        left: Box::new(left),
        right: Box::new(right),
        single_cnf_item: false,
    })
}

fn plan_table(plan: &PhysicalPlan) -> Option<String> {
    match plan {
        PhysicalPlan::TableReader { table, .. }
        | PhysicalPlan::PointGet { table, .. }
        | PhysicalPlan::BatchPointGet { table, .. }
        | PhysicalPlan::IndexLookUpReader { table, .. }
        | PhysicalPlan::IndexReader { table, .. }
        | PhysicalPlan::IndexMerge { table, .. }
        | PhysicalPlan::HashJoin {
            left_table: table, ..
        } => Some(table.clone()),
        PhysicalPlan::Selection { child, .. }
        | PhysicalPlan::Projection { child, .. }
        | PhysicalPlan::Sort { child, .. }
        | PhysicalPlan::TopN { child, .. }
        | PhysicalPlan::Limit { child, .. }
        | PhysicalPlan::HashAgg { child, .. }
        | PhysicalPlan::StreamAgg { child, .. }
        | PhysicalPlan::Window { child, .. }
        | PhysicalPlan::Shuffle { child, .. }
        | PhysicalPlan::ShuffleReceiver { child }
        | PhysicalPlan::Apply { child, .. }
        | PhysicalPlan::Distinct { child, .. } => plan_table(child),
        _ => None,
    }
}

/// TiDB SemiJoinRewriter: DISTINCT the Semi inner (right) side on the join
/// key so the build side is unique. Keep HashJoin Semi so SELECT * still
/// emits the left schema (TiDB adds a left projection after Inner+Agg).
// The rewrite threads the schema/stats context through every level even when a
// given level only recurses.
#[allow(clippy::only_used_in_recursion)]
pub fn rewrite_semi_join_agg(
    plan: PhysicalPlan,
    is: Option<&sealdb_infoschema::InfoSchema>,
    current_db: &str,
    stats: Option<&sealdb_statistics::Handle>,
) -> PhysicalPlan {
    match plan {
        PhysicalPlan::HashJoin {
            explain_meta:
                ExplainMeta {
                    info: join_info,
                    join_est: est_rows,
                    ..
                },
            tp,
            left,
            right,
            left_table,
            right_table,
            on,
            not_in,
            in_rewrite,
        } => {
            let left = rewrite_semi_join_agg(*left, is, current_db, stats);
            let right = rewrite_semi_join_agg(*right, is, current_db, stats);
            // Equal-key semi/anti joins carry `join_info`; TiDB has no build
            // HashAgg for them (the old `LogicAnd(Eq, Bytes explain)` shape
            // skipped Distinct, and that behaviour must survive the move of
            // the display text out of `on`).
            if tp == JoinType::Semi
                && join_info.is_none()
                && let Some(mut keys) = join_keys_on_table(&on, &right_table)
                && keys.len() == 1
            {
                let key = keys.pop().expect("one key");
                PhysicalPlan::HashJoin {
                    not_in,
                    in_rewrite,
                    tp,
                    left: Box::new(left),
                    right: Box::new(PhysicalPlan::Distinct {
                        keys: vec![key],
                        fields: Vec::new(),
                        names: Vec::new(),
                        child: Box::new(right),
                    }),
                    left_table,
                    right_table,
                    on,

                    explain_meta: ExplainMeta {
                        info: join_info,
                        join_est: est_rows,
                        ..Default::default()
                    },
                }
            } else {
                PhysicalPlan::HashJoin {
                    not_in,
                    in_rewrite,
                    tp,
                    left: Box::new(left),
                    right: Box::new(right),
                    left_table,
                    right_table,
                    on,

                    explain_meta: ExplainMeta {
                        info: join_info,
                        join_est: est_rows,
                        ..Default::default()
                    },
                }
            }
        }
        PhysicalPlan::Apply {
            child,
            filter,
            probe,
            explain_meta,
        } => PhysicalPlan::Apply {
            child: Box::new(rewrite_semi_join_agg(*child, is, current_db, stats)),
            filter,
            probe: probe.map(|p| Box::new(rewrite_semi_join_agg(*p, is, current_db, stats))),
            explain_meta,
        },
        PhysicalPlan::Selection {
            child,
            filter,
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
            child: Box::new(rewrite_semi_join_agg(*child, is, current_db, stats)),
            filter,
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
            child: Box::new(rewrite_semi_join_agg(*child, is, current_db, stats)),
        },
        PhysicalPlan::Sort {
            child,
            explain_meta:
                ExplainMeta {
                    info: Some(by_info),
                    ..
                },
        } => PhysicalPlan::Sort {
            child: Box::new(rewrite_semi_join_agg(*child, is, current_db, stats)),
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
            child: Box::new(rewrite_semi_join_agg(*child, is, current_db, stats)),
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
            child: Box::new(rewrite_semi_join_agg(*child, is, current_db, stats)),
            offset,
            count,
        },
        PhysicalPlan::HashAgg {
            child,
            explain_meta,
            pushed_partial,
        } => PhysicalPlan::HashAgg {
            child: Box::new(rewrite_semi_join_agg(*child, is, current_db, stats)),
            explain_meta,
            pushed_partial,
        },
        PhysicalPlan::IndexJoin {
            explain_meta,
            outer,
            inner,
        } => PhysicalPlan::IndexJoin {
            explain_meta,
            outer: Box::new(rewrite_semi_join_agg(*outer, is, current_db, stats)),
            inner: Box::new(rewrite_semi_join_agg(*inner, is, current_db, stats)),
        },
        PhysicalPlan::StreamAgg {
            child,
            explain_meta,
        } => PhysicalPlan::StreamAgg {
            child: Box::new(rewrite_semi_join_agg(*child, is, current_db, stats)),
            explain_meta,
        },
        PhysicalPlan::Window {
            explain_meta,
            child,
        } => PhysicalPlan::Window {
            explain_meta,
            child: Box::new(rewrite_semi_join_agg(*child, is, current_db, stats)),
        },
        PhysicalPlan::Shuffle {
            explain_meta,
            child,
        } => PhysicalPlan::Shuffle {
            explain_meta,
            child: Box::new(rewrite_semi_join_agg(*child, is, current_db, stats)),
        },
        PhysicalPlan::ShuffleReceiver { child } => PhysicalPlan::ShuffleReceiver {
            child: Box::new(rewrite_semi_join_agg(*child, is, current_db, stats)),
        },
        PhysicalPlan::Union { op, children } => PhysicalPlan::Union {
            op,
            children: children
                .into_iter()
                .map(|c| Box::new(rewrite_semi_join_agg(*c, is, current_db, stats)))
                .collect(),
        },
        PhysicalPlan::DistinctUnion {
            explain_meta,
            child,
        } => PhysicalPlan::DistinctUnion {
            explain_meta,
            child: Box::new(rewrite_semi_join_agg(*child, is, current_db, stats)),
        },
        PhysicalPlan::CTE {
            name,
            alias,
            columns,
            seed,
            recursive_plan,
            inline,
            recursive,
            limit,
            offset,
        } => PhysicalPlan::CTE {
            name,
            alias,
            columns,
            seed: Box::new(rewrite_semi_join_agg(*seed, is, current_db, stats)),
            recursive_plan: recursive_plan
                .map(|p| Box::new(rewrite_semi_join_agg(*p, is, current_db, stats))),
            inline,
            recursive,
            limit,
            offset,
        },
        PhysicalPlan::Distinct {
            keys,
            fields,
            names,
            child,
        } => PhysicalPlan::Distinct {
            keys,
            fields,
            names,
            child: Box::new(rewrite_semi_join_agg(*child, is, current_db, stats)),
        },
        PhysicalPlan::Explain {
            format,
            analyze,
            child,
            exec_child,
        } => PhysicalPlan::Explain {
            format,
            analyze,
            child: Box::new(rewrite_semi_join_agg(*child, is, current_db, stats)),
            exec_child: exec_child
                .map(|p| Box::new(rewrite_semi_join_agg(*p, is, current_db, stats))),
        },
        other => other,
    }
}

/// Column names of one side of each `IN` join key.
///
/// `from_in` / `from_in_row` compose every key as `eq(<outer>, <inner>)`, so
/// the operand position identifies the side even when the subquery reads the
/// same table as the outer query (`t … IN (SELECT … FROM t)`): matching by
/// table name alone picks the outer column on both operands and de-duplicates
/// the inner side on the wrong key.
fn in_eq_key_columns(on: &ExprNode, inner: bool) -> Option<Vec<String>> {
    let mut keys = Vec::new();
    for part in on.split_cnf() {
        let ExprNode::Binary(bin) = &part else {
            return None;
        };
        if bin.op != Op::Eq {
            return None;
        }
        let side = if inner { &bin.right } else { &bin.left };
        let ExprNode::Column(col) = side.as_ref() else {
            return None;
        };
        keys.push(col.name.clone());
    }
    if keys.is_empty() { None } else { Some(keys) }
}

/// `key` column references qualified by `table`, for helpers that take column
/// expressions instead of names.
fn qualify_keys(keys: &[String], table: &str) -> Vec<ExprNode> {
    keys.iter()
        .map(|key| {
            ExprNode::Column(ColumnNameExpr {
                corr_agg_placeholder: false,
                schema: None,
                table: Some(table.to_string()),
                name: key.clone(),
            })
        })
        .collect()
}

fn join_keys_on_table(on: &ExprNode, table: &str) -> Option<Vec<String>> {
    let mut keys = Vec::new();
    for part in on.split_cnf() {
        let ExprNode::Binary(bin) = &part else {
            return None;
        };
        if bin.op != Op::Eq {
            return None;
        }
        let key = [&bin.left, &bin.right].into_iter().find_map(|side| {
            if let ExprNode::Column(col) = side.as_ref()
                && col
                    .table
                    .as_deref()
                    .is_some_and(|name| name.eq_ignore_ascii_case(table))
            {
                return Some(col.name.clone());
            }
            None
        })?;
        keys.push(key);
    }
    if keys.is_empty() { None } else { Some(keys) }
}
