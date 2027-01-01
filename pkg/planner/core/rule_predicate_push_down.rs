/// predicate pushdown (TiDB `rule_predicate_push_down.go`).
/// CNF conjuncts without subqueries attach to TableReader / IndexLookUp /
/// IndexReader (coprocessor-filter analog). Join-local predicates push to each side;
/// outer-join inner-side filters stay residual. Completeness wave: TiKV
/// Coprocessor DAG / CopClient.
use super::physical_plans::{ApplyForm, ExplainMeta, JoinType, PhysicalPlan};
use crate::core::planbuilder::pins_unique_key;
use sealdb_infoschema::InfoSchema;
use sealdb_parser::ast::ExprNode;
use sealdb_parser::ast::expressions::{BinaryOpExpr, ColumnNameExpr};
use sealdb_parser::opcode::Op;
use sealdb_types::Datum;

pub fn predicate_push_down(
    plan: PhysicalPlan,
    filter: &ExprNode,
    is: Option<&InfoSchema>,
    current_db: &str,
) -> PhysicalPlan {
    predicate_push_down_with_aliases(plan, filter, is, current_db, &[])
}

/// `(alias-or-name, physical table name)` pairs for the query being planned.
pub type QueryAliases = [(String, String)];

/// Like [`predicate_push_down`], with the query's alias → physical-table map so
/// column types are read from the aliased table rather than a same-named one.
pub fn predicate_push_down_with_aliases(
    plan: PhysicalPlan,
    filter: &ExprNode,
    is: Option<&InfoSchema>,
    current_db: &str,
    aliases: &QueryAliases,
) -> PhysicalPlan {
    // TiDB `mysql.opt_rule_blacklist('predicate_push_down')`: the rule never
    // runs, so the filter stays a root `Selection` and the scan below it keeps
    // the table's full row count. `buildSelection` sizes that `Selection` with
    // the 0.8 `selectionFactor` because no range was derived for it.
    if super::blacklist::opt_rule_disabled("predicate_push_down") {
        let Some(filter) = ExprNode::compose_cnf(filter.split_cnf()) else {
            return plan;
        };
        let est_rows = super::explain::est_rows(&plan) * 0.8;
        return if filter.has_subquery() {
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
                    selection_est: Some(est_rows),
                    ..Default::default()
                },
                child: Box::new(plan),
                filter,
            }
        };
    }
    push_into(plan, filter.split_cnf(), is, current_db, aliases)
}

/// Resolve a table qualifier/alias to its physical table name.
fn aliased_table<'a>(table: &'a str, aliases: &'a QueryAliases) -> &'a str {
    aliases
        .iter()
        .find(|(alias, _)| alias.eq_ignore_ascii_case(table))
        .map(|(_, physical)| physical.as_str())
        .unwrap_or(table)
}

pub fn eq_column_consts(selection: Option<&ExprNode>) -> Vec<(String, Datum)> {
    selection
        .map(|expr| {
            expr.split_cnf()
                .into_iter()
                .filter_map(|item| item.eq_column_const())
                .collect()
        })
        .unwrap_or_default()
}

/// Like [`eq_column_consts`], but an equality on an expression reports the
/// expression's canonical text (`tidb_shard(a) = 8` → `tidb_shard(a)`), which
/// is how an expression index part is pinned.
pub fn eq_key_consts(selection: Option<&ExprNode>) -> Vec<(String, Datum)> {
    selection
        .map(|expr| {
            expr.split_cnf()
                .into_iter()
                .filter_map(|item| {
                    item.eq_key_const().or_else(|| {
                        let pattern = sealdb_statistics::pseudo::like_pattern(&item)?;
                        (!pattern.has_wildcard)
                            .then_some((pattern.column, Datum::Bytes(pattern.prefix)))
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn push_into(
    plan: PhysicalPlan,
    conjuncts: Vec<ExprNode>,
    is: Option<&InfoSchema>,
    current_db: &str,
    aliases: &QueryAliases,
) -> PhysicalPlan {
    if conjuncts.is_empty() {
        return plan;
    }
    match plan {
        // Lateral `Apply(CARTESIAN inner join)`: WHERE conjuncts that only
        // reference outer columns filter the Build side before the probe runs.
        PhysicalPlan::Apply {
            child,
            filter: apply_filter,
            probe: Some(probe),
            explain_meta,
        } if explain_meta.apply_form == ApplyForm::CartesianInner => {
            let mut probe_tables = std::collections::HashSet::new();
            super::explain::collect_plan_tables(&probe, &mut probe_tables);
            let (pushable, residual): (Vec<ExprNode>, Vec<ExprNode>) =
                conjuncts.into_iter().partition(|expr| {
                    expr.referenced_columns().iter().all(|(table, _)| {
                        table
                            .as_deref()
                            .is_none_or(|t| !probe_tables.contains(&t.to_ascii_lowercase()))
                    })
                });
            let mut child = *child;
            for expr in &pushable {
                child = predicate_push_down(child, expr, is, current_db);
            }
            let apply = PhysicalPlan::Apply {
                child: Box::new(child),
                filter: apply_filter,
                probe: Some(probe),
                explain_meta,
            };
            if residual.is_empty() {
                apply
            } else {
                wrap_residual(apply, residual)
            }
        }
        // An MVIndex merge keeps its `JSON_OVERLAPS` re-check at the merge root
        // (TiDB cannot push it into the cop task). The predicate pushdown has
        // already folded the WHERE conjuncts into the merge arms and the probe
        // `Selection`; wrapping another `Selection` would double-count them.
        PhysicalPlan::Selection {
            child,
            filter,
            explain_meta:
                explain_meta @ ExplainMeta {
                    selection_est: est_rows,
                    ..
                },
        } if matches!(child.as_ref(), PhysicalPlan::IndexMerge { .. }) => PhysicalPlan::Selection {
            explain_meta: ExplainMeta {
                selection_est: est_rows,
                ..explain_meta
            },
            child,
            filter,
        },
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
                    cop_selection_info,
                    ..
                },
            ..
        } => {
            let table_info = statement_table_info(is, current_db, &table);
            let domains = table_info
                .as_ref()
                .map(|info| super::planbuilder::pseudo_column_domains(info))
                .unwrap_or_default();
            // A predicate derived across a join key (`t1.col < '…'` mirrored
            // into `t2.col < '…'`) reaches the reader as a raw string literal;
            // TiDB compares temporal columns with a `Time` datum, and EXPLAIN
            // renders that as `1976-09-09 20:21:11.000000`.
            let conjuncts: Vec<ExprNode> = match table_info {
                Some(info) => conjuncts
                    .into_iter()
                    .map(|conjunct| coerce_temporal_comparison(&conjunct, info).unwrap_or(conjunct))
                    .collect(),
                None => conjuncts,
            };
            // TiDB rewrites a homogeneous `BETWEEN` into `>=` / `<=` before
            // planning (EXPLAIN prints `ge(…), le(…)`, and partition pruning
            // sees the two ranges). Mixed operand kinds keep the single node.
            let conjuncts: Vec<ExprNode> = conjuncts
                .into_iter()
                .flat_map(|c| match fold_homogeneous_between(&c, table_info) {
                    // The rewrite yields `ge(…) AND le(…)`: keep the two range
                    // comparisons as separate conjuncts so each can be pruned /
                    // folded away on its own.
                    Some(folded) => folded.split_cnf_all(),
                    None => vec![c],
                })
                .collect();
            let (pushable, residual): (Vec<_>, Vec<_>) = conjuncts.into_iter().partition(|expr| {
                !expr.has_subquery()
                    && cop_pushable(expr, &table)
                    && !references_virtual_column(expr, table_info)
            });
            // `c BETWEEN T::MIN AND T::MAX` covers the whole domain of a NOT
            // NULL column: it filters nothing, so TiDB folds it away and the
            // scan stays a bare TableFullScan.
            let mut pushable: Vec<_> = pushable
                .into_iter()
                .filter(|expr| {
                    !table_info
                        .as_ref()
                        .is_some_and(|info| full_domain_conjunct(info, expr))
                })
                .map(|expr| expr.rewrite_row_in_dnf())
                .collect();
            // TiDB `PredicateSimplification` runs after the join pushdown, so a
            // derived bound (`col < c` mirrored across `t1.col = t2.col`) still
            // prunes the IN list that arrived with the table's own filter.
            crate::core::rule_constant_fold::prune_in_list_by_scalars(&mut pushable, table_info);
            // `pk = const` → PointGet (TiDB cte HASH_JOIN on PK CTE).
            if residual.is_empty()
                && pushed.is_none()
                && let Some(handle) = pk_eq_handle(is, current_db, &table, &pushable)
            {
                return PhysicalPlan::PointGet {
                    table,
                    handle: Some(handle),
                    index: None,
                    index_columns: Vec::new(),
                    partition_names,
                    lock: false,
                    explain_meta: ExplainMeta::default(),
                };
            }
            // Filters that arrive after the access path was decided (join-side
            // derived predicates, null rejects) ride *above* a handle range:
            // the `TableRangeScan` keeps the access cardinality and the cop
            // `Selection` filters it. Fold them into the EXPLAIN-only range
            // marker so the scan shape matches TiDB and re-derive the reader
            // estimate from the accumulated cop filters.
            let mut filter_est = filter_est;
            let mut range_scan = range_scan;
            // A pseudo full scan that receives a pure clustered-handle
            // predicate (e.g. an outer-join ON bound mirrored onto the
            // null-supplying side) gets the handle range TiDB's ranger would
            // have built at access time.
            if stats_pseudo
                && range_scan.is_none()
                && pushed.is_none()
                && let Some(info) = table_info.as_ref()
                && let Some(filters) = ExprNode::compose_cnf(pushable.clone())
                && let Some((range, est)) = super::planbuilder::derived_clustered_handle_range(
                    info,
                    &filters,
                    row_count.abs().max(1.0),
                )
            {
                range_scan = Some(range);
                if est.is_some() {
                    filter_est = est;
                }
            }
            if let Some(raw) = range_scan.as_deref() {
                // A marker with an access-time `SEL:` already describes its
                // residual filter; leave it alone. Any other marker (a bare
                // handle range, or our own `SCAN:` one) folds in the cop
                // filters that were pushed after the access path was decided
                // (join-side derived predicates, null rejects), so they render
                // as the cop `Selection` above the range.
                let mut parts = raw.split('\u{1}');
                let base = parts.next().unwrap_or(raw).to_string();
                // Keep the access-time markers the recompute does not own
                // (`PROJ:` above a rowid range).
                let mut preserved: Vec<&str> = Vec::new();
                let mut access_sel: Option<&str> = None;
                let mut consumed: Option<&str> = None;
                for part in parts {
                    if let Some(sel) = part.strip_prefix("SEL:") {
                        access_sel = Some(sel);
                    } else if let Some(range) = part.strip_prefix("CONSUMED:") {
                        consumed = Some(range);
                    } else if !part.starts_with("SCAN:") {
                        preserved.push(part);
                    }
                }
                let access_rows = raw
                    .split('\u{1}')
                    .find_map(|part| {
                        part.strip_prefix("SCAN:")
                            .and_then(|rows| rows.parse::<f64>().ok())
                    })
                    // With an access-time `SEL:` marker, `filter_est` is the
                    // post-filter estimate; the access cardinality is the
                    // reader's `row_count`. Without one, `filter_est` already
                    // carries the range cardinality.
                    .or(if access_sel.is_some() {
                        Some(row_count)
                    } else {
                        filter_est
                    })
                    .unwrap_or(row_count);
                let filters = and_opt(
                    ExprNode::compose_cnf(pushable.clone())
                        .map(|f| simplify_or_arms(f, table_info)),
                    pushed.clone(),
                );
                if let Some(filters) = filters.as_ref() {
                    // The `TableRangeScan` handle is the clustered primary
                    // key, or the implicit `_tidb_rowid` of a heap table —
                    // `handle_column` falls back to the first integer column
                    // for the latter, which is *not* the seek key.
                    let handle = table_info.as_ref().map(|info| {
                        if info.pk_is_handle {
                            info.handle_column()
                                .map(|column| column.name.o().to_string())
                                .unwrap_or_else(|| "_tidb_rowid".to_string())
                        } else {
                            "_tidb_rowid".to_string()
                        }
                    });
                    // The `TableRangeScan` already encodes the handle
                    // conjuncts (`id BETWEEN …`); only the other cop
                    // filters belong to the `Selection` above it.
                    let mut above: Vec<ExprNode> = Vec::new();
                    let mut fresh = false;
                    for conjunct in filters.split_cnf() {
                        let rendered = super::explain::explain_pushed_filter(&table, &conjunct);
                        // The access range already enforces this conjunct.
                        if consumed.is_some_and(|range| range.contains(&rendered)) {
                            continue;
                        }
                        if handle.as_ref().is_some_and(|handle| {
                            sealdb_statistics::pseudo::conjunct_bound_sets(&conjunct)
                                .is_some_and(|(name, _)| name.eq_ignore_ascii_case(handle))
                        }) {
                            continue;
                        }
                        if above
                            .iter()
                            .any(|seen| seen.restore_string() == conjunct.restore_string())
                        {
                            continue;
                        }
                        if !access_sel.is_some_and(|sel| sel.contains(&rendered)) {
                            fresh = true;
                        }
                        above.push(conjunct);
                    }
                    if fresh {
                        // Pseudo selectivity (0.999 per null-reject). Analyzed
                        // ranges with no NULLs are corrected later by
                        // `refine_null_reject_scan_est` (plan_cost_ver2 → 10.00).
                        let sel = sealdb_statistics::pseudo::selectivity(&above, 1.0, None)
                            .unwrap_or(1.0);
                        filter_est = Some(access_rows * sel);
                        let mut info: Vec<String> = above
                            .iter()
                            .map(|expr| super::explain::explain_pushed_filter(&table, expr))
                            .collect();
                        info.sort();
                        let preserved = if preserved.is_empty() {
                            String::new()
                        } else {
                            format!("\u{1}{}", preserved.join("\u{1}"))
                        };
                        range_scan = Some(format!(
                            "{base}{preserved}\u{1}SCAN:{access_rows}\u{1}SEL:{}",
                            info.join(", ")
                        ));
                    }
                }
            }
            let pushed = and_opt(
                ExprNode::compose_cnf(pushable).map(|f| simplify_or_arms(f, table_info)),
                pushed,
            );
            // Fresh push onto a full scan: derive filter_est from the combined
            // cop filters (`or(eq(a, 1), 0)` → eq NDV = 10, not selectionFactor).
            // Prefer `explain::filter_selectivity` so builtins with a known
            // TiDB factor (`json_memberof` → 0.001) win over the generic
            // pseudo `selectionFactor` (0.8). Analyzed tables recompute via
            // `stats_filter_selectivity` so a MERGE-inlined outer filter
            // (`cte.a < 18` rebound onto `tc`) shrinks the reader past the
            // seed's alone (`TestCTEMergeHint` → TableReader 4.00).
            let filter_est = if range_scan.is_none()
                && let Some(filter) = pushed.as_ref()
            {
                let rows = row_count.abs().max(1.0);
                // Analyzed recomputation is CTE-scoped: MERGE-inlined rebound
                // filters need `stats_filter_selectivity`, but applying it to
                // every analyzed full scan regresses suites like
                // `ddl/db_partition` (`eq(t.a,"4")` must stay 1.00).
                if !stats_pseudo && super::planbuilder::cte_seed_outputs_active() {
                    super::planbuilder::stats_filter_selectivity(
                        table_info,
                        super::planbuilder::statement_stats(&table).as_ref(),
                        filter,
                    )
                    .map(|sel| rows * sel)
                    .or(filter_est)
                } else if !stats_pseudo {
                    filter_est
                } else if crate::core::explain::filter_has_like(filter) {
                    // Skip LIKE so `est_rows` can use the 5325.33 like+col factor.
                    None
                } else if let Some(sel) = crate::core::explain::filter_selectivity_with_domains(
                    filter, &domains,
                )
                .or_else(|| {
                    sealdb_statistics::pseudo::selectivity_with_domains(
                        &filter.split_cnf(),
                        rows,
                        None,
                        &domains,
                    )
                }) {
                    let computed = rows * sel;
                    if computed < 1e-12 {
                        // `isnull ∧ ¬isnull` (and other empty ranges) win over
                        // a stale single-conjunct est.
                        Some(0.0)
                    } else if let Some(prev) = filter_est.filter(|p| *p > 0.0 && *p <= 100.0) {
                        // Unique / IN-list ranger est (1, 2, …) stays ahead of
                        // pseudo NDV products (0.01, 20, …).
                        Some(prev)
                    } else {
                        // Refresh partial pushes (`not(isnull)` → 9990) once
                        // richer filters arrive (`gt`+`ne` → 3583.33).
                        Some(computed)
                    }
                } else {
                    filter_est
                }
            } else {
                filter_est
            };
            wrap_residual(
                PhysicalPlan::TableReader {
                    table,
                    partitions,
                    // Newer conjuncts first (TiDB: pushed ON/like before view WHERE).
                    row_count,
                    keep_order: false,
                    pushed,
                    explain_meta: ExplainMeta {
                        data_limit,
                        partition_access,
                        partition_names,
                        range_scan,
                        filtered_est: filter_est,
                        stats_pseudo,
                        cop_selection_info,
                        ..Default::default()
                    },
                },
                residual,
            )
        }
        PhysicalPlan::PartitionUnion { children } => PhysicalPlan::PartitionUnion {
            children: children
                .into_iter()
                .map(|c| push_into(c, conjuncts.clone(), is, current_db, aliases))
                .collect(),
        },
        // TiDB builds `PhysicalUnionScan` after predicate pushdown, so the
        // table's conjuncts still reach the access path below it (the merge's
        // probe `Selection`); the UnionScan keeps re-applying them to the
        // uncommitted rows it merges in.
        PhysicalPlan::UnionScan {
            explain_meta,
            child,
            ..
        } => {
            // TiDB builds `PhysicalUnionScan` *after* predicate pushdown, so
            // the scan's filter shows the conjuncts pushed into this side
            // (including the join's `not(isnull(key))` on the null-supplying
            // build side). Keep the original `NOT BETWEEN` rendering.
            let mut info = explain_meta.info.unwrap_or_default();
            let extra: Vec<String> = conjuncts
                .iter()
                .filter(|conjunct| {
                    matches!(
                        conjunct,
                        ExprNode::Unary(unary)
                            if unary.op == Op::Not
                                && matches!(
                                    unary.expr.as_ref(),
                                    ExprNode::IsNull(isnull) if !isnull.not
                                )
                    )
                })
                .map(|conjunct| super::explain::explain_union_scan_filter("t", conjunct))
                .collect();
            if !extra.is_empty() {
                // `info` is a comma-joined expression list whose items may
                // themselves contain `, ` (`not(and(ge(col, 1), le(col, 2)))`),
                // so never split it; append the new conjuncts instead.
                for filter in extra {
                    if info.is_empty() {
                        info = filter;
                    } else if !info.contains(&filter) {
                        info.push_str(", ");
                        info.push_str(&filter);
                    }
                }
            }
            let child = push_into(*child, conjuncts, is, current_db, aliases);
            let est_rows = super::explain::est_rows(&child);
            PhysicalPlan::UnionScan {
                child: Box::new(child),
                explain_meta: super::physical_plans::ExplainMeta {
                    union_scan_est: est_rows,
                    info: Some(info),
                    ..Default::default()
                },
            }
        }
        PhysicalPlan::IndexLookUpReader {
            table,
            index,
            partitions,
            row_count,
            push_down,
            handle_offsets,
            pushed,
            explain_meta:
                ExplainMeta {
                    index_columns,
                    partition_access,
                    partition_names,
                    index_range_scan: range_scan,
                    selection_info,
                    probe_selection_info,
                    ..
                },
            ..
        } => {
            // `c BETWEEN T::MIN AND T::MAX` covers the whole domain of a NOT
            // NULL column: it filters nothing, so TiDB folds it away and the
            // scan stays a bare TableFullScan.
            let table_info = statement_table_info(is, current_db, &table);
            // TiDB rewrites a homogeneous `BETWEEN` before planning, so the
            // probe-side `Selection` prints `ge(…), le(…)` conjuncts.
            let conjuncts: Vec<ExprNode> = conjuncts
                .into_iter()
                .flat_map(|c| match fold_homogeneous_between(&c, table_info) {
                    Some(folded) => folded.split_cnf_all(),
                    None => vec![c],
                })
                .collect();
            let (pushable, residual): (Vec<_>, Vec<_>) = conjuncts.into_iter().partition(|expr| {
                !expr.has_subquery()
                    && cop_pushable(expr, &table)
                    && !references_virtual_column(expr, table_info)
            });
            // Every secondary index stores the row handle, so predicates on the
            // handle (or on a common-handle key column) are evaluated in the
            // index cop task and do not need the table probe.
            let handle_cols: Vec<String> = table_info
                .as_ref()
                .map(|info| {
                    if info.pk_is_handle {
                        info.handle_column()
                            .map(|c| vec![c.name.o().to_string()])
                            .unwrap_or_default()
                    } else if info.common_handle {
                        info.indices
                            .iter()
                            .find(|idx| idx.primary)
                            .map(|idx| idx.columns.iter().map(|c| c.name.o().to_string()).collect())
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    }
                })
                .unwrap_or_default();
            let pushable: Vec<_> = pushable
                .into_iter()
                .filter(|expr| {
                    !table_info
                        .as_ref()
                        .is_some_and(|info| full_domain_conjunct(info, expr))
                })
                .map(|expr| expr.rewrite_row_in_dnf())
                .collect();
            // A predicate TiDB cannot push into cop (`tidb_shard(a) = 8`) can
            // still become the index access range: the ranger detaches it from
            // the filter and the scan seeks.
            // TiDB ranger: predicates on the index prefix become the access
            // range of the Build side, so `IndexLookUp` seeks instead of
            // scanning the whole index. The range keeps its own estRows while
            // leftover index predicates stay a `Selection(Build)`.
            let mut selection_info = selection_info;
            let mut row_count = row_count;
            // Joins push the same conjuncts into their children more than once
            // (a derived table's `WHERE` is pushed when it is built and again
            // from the join side), and TiDB collapses duplicates by expression.
            // Anything this reader already holds is already a cop filter or the
            // seek itself, so a repeated push changes nothing.
            // A second pushdown must not drop the range the ranger already
            // picked (`not(isnull(key))` added by the join null rejection).
            let mut access_range = range_scan;
            let mut range_bound_exprs: Vec<String> = Vec::new();
            // The ranger detaches the predicates it folded into the access
            // range; the range is EXPLAIN-only for execution, which re-reads
            // the scanned rows, so they stay a real filter there.
            let mut range_filter: Vec<ExprNode> = Vec::new();
            // Filters an earlier pass already pushed into this reader. The join
            // null rejection (`not(isnull(key))`) runs before the WHERE push,
            // but TiDB derives both in one `PredicatePushDown` pass, so the
            // ranger must still see the whole set and can seek on it.
            let pushed_filters: Vec<ExprNode> = pushed
                .as_ref()
                .map(|filter| filter.split_cnf_all())
                .unwrap_or_default();
            let mut pushable: Vec<ExprNode> = pushable;
            let mut residual: Vec<ExprNode> = residual;
            // A ranger-built seek already encodes the predicates it consumed,
            // and this reader can see them again (a derived table's `WHERE` is
            // pushed when it is built and again from the join side). Deriving
            // the seek from the whole set names the redundant ones.
            let encoded: Vec<String> = match access_range.as_ref() {
                Some(range)
                    if !range.text.contains("decided by")
                        && let Some(info) = table_info.as_ref()
                        && let Some(index_info) = info
                            .indices
                            .iter()
                            .find(|idx| idx.name.o().eq_ignore_ascii_case(&index)) =>
                {
                    let mut candidates: Vec<ExprNode> = pushable
                        .iter()
                        .chain(residual.iter())
                        .chain(pushed_filters.iter())
                        .cloned()
                        .collect();
                    candidates.dedup_by(|a, b| a.restore_string() == b.restore_string());
                    match super::access_range::index_access_range(
                        info,
                        index_info,
                        &candidates,
                        row_count,
                        super::planbuilder::statement_stats(&table).as_ref(),
                    ) {
                        Some(access) if access.range.text == range.text => {
                            range_bound_exprs = access
                                .bound
                                .iter()
                                .map(|bound| bound.restore_string())
                                .collect();
                            access
                                .consumed
                                .iter()
                                .map(|consumed| consumed.restore_string())
                                .collect()
                        }
                        _ => Vec::new(),
                    }
                }
                _ => Vec::new(),
            };
            if !encoded.is_empty() {
                let redundant =
                    |expr: &ExprNode| encoded.iter().any(|used| used == &expr.restore_string());
                pushable.retain(|expr| !redundant(expr));
                residual.retain(|expr| !redundant(expr));
            }
            // Earlier filters the seek cannot account for. When the reader
            // already carries a range but its table metadata is unavailable
            // (an inner derived table pushed again from the join side), the
            // range is authoritative: those filters built the seek and must not
            // be re-added as cop filters.
            let carried: Vec<ExprNode> = if access_range.is_some() && encoded.is_empty() {
                Vec::new()
            } else {
                pushed_filters
                    .into_iter()
                    .filter(|carried_expr| {
                        !pushable
                            .iter()
                            .any(|new| new.restore_string() == carried_expr.restore_string())
                            && !encoded
                                .iter()
                                .any(|used| used == &carried_expr.restore_string())
                    })
                    .collect()
            };
            // The range the reader entered this pass with: a new seek below
            // rebuilds the estimate from scratch, so the build-side filters must
            // not be counted twice.
            let mut reset_rows_to_range = false;
            // Set when earlier filters plus the new ones form one cop filter
            // set: the rendered `Selection`s then have to cover all of them.
            let mut combined_filters: Option<Vec<ExprNode>> = None;
            if access_range.is_none()
                && let Some(info) = table_info.as_ref()
                && let Some(index_info) = info
                    .indices
                    .iter()
                    .find(|idx| idx.name.o().eq_ignore_ascii_case(&index))
                && let Some(access) = super::access_range::index_access_range(
                    info,
                    index_info,
                    &{
                        let mut candidates: Vec<ExprNode> =
                            pushable.iter().chain(residual.iter()).cloned().collect();
                        candidates.extend(carried.iter().cloned());
                        candidates
                    },
                    row_count,
                    super::planbuilder::statement_stats(&table).as_ref(),
                )
            {
                let consumed = |expr: &ExprNode| {
                    access
                        .consumed
                        .iter()
                        .any(|c| c.restore_string() == expr.restore_string())
                };
                pushable.retain(|expr| {
                    if consumed(expr) {
                        range_filter.push(expr.clone());
                        false
                    } else {
                        true
                    }
                });
                residual.retain(|expr| {
                    if consumed(expr) {
                        range_filter.push(expr.clone());
                        false
                    } else {
                        true
                    }
                });
                if !carried.is_empty() {
                    let mut filters: Vec<ExprNode> = carried
                        .iter()
                        .filter(|expr| !consumed(expr))
                        .cloned()
                        .collect();
                    filters.extend(pushable.iter().cloned());
                    combined_filters = Some(filters);
                }
                selection_info = None;
                range_bound_exprs = access
                    .bound
                    .iter()
                    .map(|bound| bound.restore_string())
                    .collect();
                row_count = if access.range.pseudo && access.range.filter_rows > 0.0 {
                    access.range.filter_rows
                } else {
                    access.range.rows
                };
                access_range = Some(access.range);
            } else if !carried.is_empty() && access_range.is_some() {
                // The seek already exists, so this pass only adds cop filters;
                // rebuild the estimate from the range before counting them.
                reset_rows_to_range = true;
            }
            if combined_filters.is_none() && !carried.is_empty() {
                // Re-partition the whole cop filter set so no earlier predicate
                // is lost from the rendered `Selection`s (or its estimate).
                let mut filters: Vec<ExprNode> = carried.clone();
                filters.extend(pushable.iter().cloned());
                combined_filters = Some(filters);
            }
            // A full index scan can only push predicates whose columns live in
            // the index (plus the row handle it stores); the rest filter the
            // probed table rows (Selection(Probe)).
            // A prefix index stores only `name(2)`, so a residual filter on the
            // prefix column (a `like` that merely seeded the access range) can
            // only be answered from the probed table row: `Selection(Probe)`.
            let prefix_cols: Vec<String> = table_info
                .as_ref()
                .and_then(|info| {
                    info.indices
                        .iter()
                        .find(|idx| idx.name.o().eq_ignore_ascii_case(&index))
                })
                .map(|idx| {
                    idx.columns
                        .iter()
                        .filter(|c| c.length != -1)
                        .map(|c| c.name.o().to_string())
                        .collect()
                })
                .unwrap_or_default();
            let on_probe = |expr: &ExprNode| {
                let cols = expr.referenced_columns();
                cols.iter()
                    .any(|(_, col)| prefix_cols.iter().any(|p| p.eq_ignore_ascii_case(col)))
                    || !cols.iter().all(|(_, col)| {
                        index_columns.iter().any(|c| c.eq_ignore_ascii_case(col))
                            || handle_cols.iter().any(|c| c.eq_ignore_ascii_case(col))
                    })
            };
            let combined_range = combined_filters.is_some();
            let (index_side, probe_side): (Vec<_>, Vec<_>) =
                if let Some(filters) = combined_filters.take() {
                    filters.into_iter().partition(|expr| !on_probe(expr))
                } else if pushed.is_some() && access_range.is_none() {
                    (pushable, Vec::new())
                } else {
                    pushable.into_iter().partition(|expr| !on_probe(expr))
                };
            // Build-side residual predicates (columns in the index but not
            // encoded by the range) stay a cop `Selection(Build)`. A full index
            // scan keeps its table cardinality on `IndexFullScan` and only the
            // Selection shrinks.
            if (combined_range || access_range.is_some() || pushed.is_none())
                && let Some(filter) = ExprNode::compose_cnf(index_side.clone())
            {
                if access_range.is_some() {
                    if reset_rows_to_range && let Some(range) = access_range.as_ref() {
                        row_count = range.rows;
                    }
                    // TiDB's pseudo `Selectivity` returns `1 / rowCount` once an
                    // equality pins a UNIQUE key (nullable unique column or a
                    // single-column PRIMARY KEY), so `b <= 2 AND a = 2010` over
                    // an `idx1(b)` range keeps `3323.33 × 1e-4` rows.
                    let unique_pin = table_info
                        .as_ref()
                        .is_some_and(|info| pins_unique_key(info, &filter));
                    let sel = unique_pin
                        .then_some(1.0 / 10_000.0)
                        .or_else(|| crate::core::explain::filter_selectivity(&filter));
                    let pseudo_range = access_range.as_ref().is_some_and(|range| range.pseudo);
                    if let Some(sel) = sel
                        && (!pseudo_range || unique_pin)
                    {
                        row_count *= sel;
                    }
                }
                selection_info = Some(crate::core::explain::explain_pushed_filter(&table, &filter));
                // A wildcard LIKE residual on the build side keeps TiDB's
                // pseudo range selectivity over the scan (`like(a, "测试%")`
                // over 250 range rows → 6.25), while a probe-side residual only
                // sizes the probe estimate.
                if access_range.as_ref().is_some_and(|range| range.pseudo)
                    && matches!(&filter, ExprNode::Like(_))
                    && sealdb_statistics::pseudo::like_pattern(&filter)
                        .is_some_and(|pattern| pattern.has_wildcard)
                    && let Some(range) = access_range.as_ref()
                    && let Some(sel) = sealdb_statistics::pseudo::selectivity(
                        std::slice::from_ref(&filter),
                        range.rows.max(1.0),
                        None,
                    )
                {
                    row_count = row_count.max(range.rows * sel);
                }
            }
            // The index scan feeds the build side, so its output cardinality is
            // what remains after the *index-side* residual only; probe-side
            // predicates must not shrink it. `IndexScanRange::filter_rows` was
            // filled by the ranger from every unused predicate, so drop the
            // probe share it folded in.
            if let Some(range) = access_range.as_mut() {
                range.filter_rows = if selection_info.is_some() {
                    row_count
                } else {
                    row_count = range.rows;
                    range.rows
                };
            }
            let probe_filter = if probe_side.is_empty() {
                None
            } else {
                ExprNode::compose_cnf(probe_side.clone())
            };
            let probe_base = access_range.as_ref().map_or(row_count, |range| range.rows);
            // A prefix-column predicate seeded the index range (`like(d, "ab%")`
            // → `["ab","ac")`), so `range.filter_rows` already accounts for it;
            // it must not shrink the probe estimate a second time.
            let probe_sel_side: Vec<ExprNode> = probe_side
                .iter()
                .filter(|expr| {
                    !expr
                        .referenced_columns()
                        .iter()
                        .any(|(_, col)| prefix_cols.iter().any(|p| p.eq_ignore_ascii_case(col)))
                })
                .cloned()
                .collect();
            let probe_est = probe_filter.as_ref().map_or(0.0, |filter| {
                if probe_sel_side.is_empty() {
                    // Prefix-column residuals stay on the probe after a
                    // truncated index seek. They were stripped from
                    // `probe_sel_side` so the range's `filter_rows` is not
                    // charged twice. A single equality keeps the range card
                    // (`t='aaaa'` on `index(t(3))` → IndexLookUp 10); a DNF
                    // residual still takes the 0.8 `selectionFactor`
                    // (`t='aaaa' OR t='a'` → 20 → 16).
                    if probe_side.iter().any(|expr| expr.split_dnf().len() > 1) {
                        return probe_base * sealdb_statistics::pseudo::SELECTION_FACTOR;
                    }
                    // A prefix-column residual that actually seeded the key
                    // range keeps the build-side card (`not in(…)` → range
                    // rows). Otherwise TiDB sizes the probe `Selection` over
                    // the scan rows (`bonjour _%` + `b = ''` → 250 / 1000).
                    if probe_side.iter().any(|expr| {
                        range_bound_exprs
                            .iter()
                            .any(|bound| bound == &expr.restore_string())
                    }) {
                        return row_count;
                    }
                    if let Some(range) = access_range.as_ref().filter(|range| range.pseudo) {
                        let sel = sealdb_statistics::pseudo::selectivity(
                            &probe_side,
                            range.rows.max(1.0),
                            None,
                        )
                        .unwrap_or(1.0);
                        return range.rows * sel;
                    }
                    if let Some(range) = access_range.as_ref() {
                        return range.rows;
                    }
                    if access_range.is_none()
                        && let Some(filter) = probe_filter.as_ref()
                    {
                        let sel = super::planbuilder::stats_filter_selectivity(
                            table_info,
                            super::planbuilder::statement_stats(&table).as_ref(),
                            filter,
                        )
                        .or_else(|| {
                            sealdb_statistics::pseudo::selectivity(
                                &probe_side,
                                probe_base.max(1.0),
                                None,
                            )
                        })
                        .unwrap_or(1.0);
                        return probe_base * sel;
                    }
                    return probe_base;
                }
                let probe_sel_filter = if probe_sel_side.len() == probe_side.len() {
                    filter.clone()
                } else {
                    ExprNode::compose_cnf(probe_sel_side.clone()).unwrap_or_else(|| filter.clone())
                };
                table_info
                    .as_ref()
                    // TiDB's pseudo `Selectivity` returns `1 / rowCount` when
                    // an equality fully pins a UNIQUE key (a nullable unique
                    // column or a single-column PRIMARY KEY): the probe
                    // estimate is the scan's rows times that selectivity
                    // (`3323.33 * 1e-4` = `0.33`), not one row.
                    .and_then(|info| {
                        pins_unique_key(info, &probe_sel_filter).then_some(1.0 / 10_000.0)
                    })
                    .map(|sel| probe_base * sel)
                    .unwrap_or_else(|| {
                        // TiDB sizes the `TableRowIDScan`'s filter from the
                        // table's column statistics (`cardinality.Selectivity`),
                        // so `c3 < 1` keeps its range rate over the rows the
                        // index range produced. Analyzed statistics win over the
                        // pseudo rates (`not(isnull(not_null_col))` is 1.0, not
                        // the `9990/10000` MinNotNull pseudo estimate).
                        let sel = super::planbuilder::stats_filter_selectivity(
                            table_info,
                            super::planbuilder::statement_stats(&table).as_ref(),
                            &probe_sel_filter,
                        )
                        .or_else(|| {
                            sealdb_statistics::pseudo::selectivity(&probe_sel_side, 10_000.0, None)
                        })
                        .unwrap_or(1.0);
                        probe_base * sel
                    })
            });
            let probe_selection_info = probe_filter
                .as_ref()
                .map(|filter| crate::core::explain::explain_pushed_filter(&table, filter))
                .or(probe_selection_info);
            wrap_residual(
                PhysicalPlan::IndexLookUpReader {
                    table,
                    index,
                    partitions,
                    row_count,
                    push_down,
                    handle_offsets,
                    pushed: and_opt(
                        pushed,
                        ExprNode::compose_cnf(
                            index_side
                                .iter()
                                .chain(probe_side.iter())
                                .chain(range_filter.iter())
                                // Carried filters are already part of `pushed`.
                                .filter(|expr| {
                                    !carried
                                        .iter()
                                        .any(|old| old.restore_string() == expr.restore_string())
                                })
                                .cloned()
                                .collect(),
                        ),
                    ),
                    explain_meta: ExplainMeta {
                        index_columns: index_columns.clone(),
                        partition_access,
                        partition_names,
                        index_range_scan: access_range,
                        selection_info,
                        probe_selection_info,
                        probe_est,
                        ..Default::default()
                    },
                    seek_ranges: None,
                },
                residual,
            )
        }
        PhysicalPlan::IndexReader {
            table,
            index,
            partitions,
            row_count,
            pushed,
            explain_meta: mut explain_meta @ ExplainMeta { .. },
            seek_ranges: _,
        } => {
            let partition_access = explain_meta.partition_access.clone();
            let partition_names = explain_meta.partition_names.clone();
            let table_info = statement_table_info(is, current_db, &table);
            let (pushable, residual): (Vec<_>, Vec<_>) = conjuncts.into_iter().partition(|expr| {
                !expr.has_subquery()
                    && cop_pushable(expr, &table)
                    && !references_virtual_column(expr, table_info)
            });
            // `c BETWEEN T::MIN AND T::MAX` covers the whole domain of a NOT
            // NULL column: it filters nothing, so TiDB folds it away and the
            // scan stays a bare TableFullScan.
            let pushable: Vec<_> = pushable
                .into_iter()
                .filter(|expr| {
                    !table_info
                        .as_ref()
                        .is_some_and(|info| full_domain_conjunct(info, expr))
                })
                .collect();
            // TiDB ranger: predicates on the index prefix become the access
            // range, so they leave the cop Selection and drive estRows. An
            // expression key part (`tidb_shard(a) = 8`) is not cop-pushable but
            // still seeks.
            let mut range_scan = explain_meta.index_range_scan.clone();
            let mut row_count = row_count;
            let mut pushable = pushable;
            let mut residual = residual;
            if range_scan.is_none()
                && pushed.is_none()
                && let Some(info) = table_info.as_ref()
            {
                let index_info = info
                    .indices
                    .iter()
                    .find(|idx| idx.name.o().eq_ignore_ascii_case(&index));
                let range_candidates: Vec<ExprNode> =
                    pushable.iter().chain(residual.iter()).cloned().collect();
                if let Some(index_info) = index_info
                    && let Some(access) = super::access_range::index_access_range(
                        info,
                        index_info,
                        &range_candidates,
                        row_count,
                        super::planbuilder::statement_stats(&table).as_ref(),
                    )
                {
                    let consumed = |expr: &ExprNode| {
                        access
                            .consumed
                            .iter()
                            .any(|c| c.restore_string() == expr.restore_string())
                    };
                    pushable.retain(|expr| !consumed(expr));
                    residual.retain(|expr| !consumed(expr));
                    row_count = access.range.filter_rows;
                    range_scan = Some(access.range);
                }
            }
            // Analyzed covering full scan: a predicate that cannot seek the
            // index leading column stays a cop Selection. Size the reader from
            // the analyzed cardinality and the column statistics rather than the
            // pseudo 10000-row estimate.
            if range_scan.is_none()
                && pushed.is_none()
                && explain_meta.filter_est.is_none()
                && let Some(info) = table_info.as_ref()
                && let Some(table_stats) = super::planbuilder::statement_stats(&table)
                && let Some(filter) = ExprNode::compose_cnf(
                    pushable
                        .iter()
                        .map(|expr| expr.rewrite_row_in_dnf())
                        .collect(),
                )
                && let Some(sel) = super::planbuilder::stats_filter_selectivity(
                    Some(info),
                    Some(&table_stats),
                    &filter,
                )
            {
                let scan_rows = table_stats.count as f64;
                if scan_rows > 0.0 {
                    let sel_rows = (scan_rows * sel).clamp(1.0, scan_rows);
                    let sel_info = super::explain::explain_pushed_filter(&table, &filter);
                    row_count = sel_rows;
                    explain_meta.filter_est = Some(super::physical_plans::FilterEstMeta {
                        selection_est: sel_rows,
                        scan_rows,
                        selection: sel_info,
                    });
                    pushable.clear();
                }
            }
            wrap_residual(
                PhysicalPlan::IndexReader {
                    table,
                    index,
                    partitions,
                    row_count,
                    pushed: and_opt(
                        pushed,
                        ExprNode::compose_cnf(
                            pushable
                                .into_iter()
                                .map(|expr| expr.rewrite_row_in_dnf())
                                .collect(),
                        ),
                    ),
                    explain_meta: ExplainMeta {
                        index_columns: explain_meta.index_columns.clone(),
                        partition_access,
                        partition_names,
                        index_range_scan: range_scan,
                        ..explain_meta
                    },
                    seek_ranges: None,
                },
                residual,
            )
        }
        PhysicalPlan::IndexMerge {
            table,
            indexes,
            partitions,
            pushed,
            intersection,
            paths,
            probe_selection,
            limit,
            keep_order,
            order_column,
            order_desc,
            explain_meta,
        } => {
            let table_info = statement_table_info(is, current_db, &table);
            let (pushable, residual): (Vec<_>, Vec<_>) = conjuncts.into_iter().partition(|expr| {
                !expr.has_subquery()
                    && cop_pushable(expr, &table)
                    && !references_virtual_column(expr, table_info)
            });
            // `c BETWEEN T::MIN AND T::MAX` covers the whole domain of a NOT
            // NULL column: it filters nothing, so TiDB folds it away and the
            // scan stays a bare TableFullScan.
            let pushable: Vec<_> = pushable
                .into_iter()
                .filter(|expr| {
                    !table_info
                        .as_ref()
                        .is_some_and(|info| full_domain_conjunct(info, expr))
                })
                .collect();
            wrap_residual(
                PhysicalPlan::IndexMerge {
                    table,
                    indexes,
                    partitions,
                    pushed: and_opt(pushed, ExprNode::compose_cnf(pushable)),
                    intersection,
                    paths,
                    probe_selection,
                    limit,
                    keep_order,
                    order_column,
                    order_desc,
                    explain_meta,
                },
                residual,
            )
        }
        PhysicalPlan::PointGet {
            table,
            handle,
            index,
            index_columns,
            partition_names,
            lock,
            explain_meta,
        } => {
            // Only the equality on the handle column itself is consumed by a
            // handle point get (`a = 1 AND b = 1` keeps `b = 1` as a filter).
            // A heap table's handle is the hidden `_tidb_rowid`; `handle_column()`
            // returns its first integer column instead, so name the rowid.
            let handle_column = (handle.is_some() && index.is_none())
                .then(|| {
                    statement_table_info(is, current_db, &table).and_then(|info| {
                        if info.pk_is_handle {
                            info.handle_column().map(|c| c.name.o().to_string())
                        } else if info.common_handle {
                            None
                        } else {
                            Some("_tidb_rowid".to_string())
                        }
                    })
                })
                .flatten();
            let key_columns = point_get_key_columns(
                is,
                current_db,
                &table,
                index.as_deref(),
                handle_column.as_deref(),
            );
            let mut residual: Vec<ExprNode> = {
                // Key values the point get already pins, used to fold the
                // remaining filters (`b + 1 = 3` with `b = 2` disappears).
                let pinned: Vec<(String, Datum)> = conjuncts
                    .iter()
                    .filter_map(|expr| expr.eq_key_const())
                    .filter(|(col, _)| key_columns.iter().any(|c| c.eq_ignore_ascii_case(col)))
                    .collect();
                conjuncts
                    .into_iter()
                    .filter_map(|expr| {
                        // The key equality is already the point get lookup.
                        if is_point_get_key(&expr, &key_columns) {
                            return None;
                        }
                        if let Some(reduced) = reduce_pinned_dnf(&expr, &key_columns) {
                            return reduced;
                        }
                        match (&handle_column, handle) {
                            (Some(col), Some(value)) => {
                                if is_handle_eq_on(&expr, value, col) {
                                    return None;
                                }
                            }
                            _ => {
                                if handle.is_some_and(|value| is_handle_eq(&expr, value)) {
                                    return None;
                                }
                            }
                        }
                        // A filter that holds for every pinned value is a no-op.
                        if matches!(
                            fold_with_pinned(&expr, &table, &pinned),
                            Some(Datum::I64(1)) | Some(Datum::U64(1))
                        ) {
                            return None;
                        }
                        Some(expr)
                    })
                    .collect()
            };
            // TiDB renders point-get table filters in sorted expression order.
            residual.sort_by_key(|expr| expr.restore_string());
            wrap_residual(
                PhysicalPlan::PointGet {
                    table,
                    handle,
                    index,
                    index_columns,
                    partition_names,
                    lock,
                    explain_meta,
                },
                residual,
            )
        }
        PhysicalPlan::BatchPointGet {
            table,
            column,
            index,
            n_keys,
            handles,
            index_columns,
            tuple_columns,
            partition_names,
            lock,
            keep_order,
            desc,
            consumed,
            explain_meta,
        } => {
            let key_columns = point_get_key_columns(is, current_db, &table, index.as_deref(), None);
            let mut residual: Vec<ExprNode> = conjuncts
                .into_iter()
                .filter_map(|expr| {
                    if !consumed.is_empty() {
                        let text = expr.restore_string();
                        return (!consumed.contains(&text)).then_some(expr);
                    }
                    if is_point_get_key(&expr, &key_columns) {
                        return None;
                    }
                    let consumed = if tuple_columns.is_empty() {
                        is_in_list_on(&expr, &column)
                    } else {
                        is_row_in_list_on(&expr, &tuple_columns)
                            || is_dnf_point_rows(&expr, &tuple_columns)
                    };
                    if consumed {
                        return None;
                    }
                    reduce_pinned_dnf(&expr, &key_columns).unwrap_or(Some(expr))
                })
                .collect();
            // TiDB renders point-get table filters in sorted expression order.
            residual.sort_by_key(|expr| expr.restore_string());
            wrap_residual(
                PhysicalPlan::BatchPointGet {
                    table,
                    column,
                    index,
                    n_keys,
                    handles,
                    index_columns,
                    tuple_columns,
                    partition_names,
                    lock,
                    keep_order,
                    desc,
                    consumed,
                    explain_meta,
                },
                residual,
            )
        }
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
            child: Box::new(push_into(*child, conjuncts, is, current_db, aliases)),
        },
        // A filter above a Sort (MergeJoin input sorts are built before the
        // WHERE pushdown) belongs below it, where the reader can absorb it as
        // a coprocessor filter.
        PhysicalPlan::Sort {
            child,
            explain_meta:
                ExplainMeta {
                    info: Some(by_info),
                    ..
                },
        } => PhysicalPlan::Sort {
            explain_meta: ExplainMeta {
                info: Some(by_info),
                ..Default::default()
            },
            child: Box::new(push_into(*child, conjuncts, is, current_db, aliases)),
        },
        PhysicalPlan::ShuffleReceiver { child } => {
            match push_into(*child, conjuncts, is, current_db, aliases) {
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
                    child: Box::new(PhysicalPlan::ShuffleReceiver { child }),
                    filter,
                },
                other => PhysicalPlan::ShuffleReceiver {
                    child: Box::new(other),
                },
            }
        }
        // Predicate pushdown sees a Shuffle-wrapped MergeJoin when
        // `tidb_merge_join_concurrency > 1`. Push into the join and keep any
        // residual Selection above the Shuffle (TiDB `Selection → Shuffle →
        // MergeJoin`).
        PhysicalPlan::Shuffle {
            explain_meta,
            child,
        } if matches!(child.as_ref(), PhysicalPlan::MergeJoin { .. }) => {
            match push_into(*child, conjuncts, is, current_db, aliases) {
                PhysicalPlan::Selection {
                    child,
                    filter,
                    explain_meta:
                        selection_meta @ ExplainMeta {
                            selection_est: est_rows,
                            ..
                        },
                } => PhysicalPlan::Selection {
                    explain_meta: {
                        let mut __selection_meta = selection_meta;
                        __selection_meta.selection_est = est_rows;
                        __selection_meta
                    },
                    child: Box::new(PhysicalPlan::Shuffle {
                        explain_meta,
                        child,
                    }),
                    filter,
                },
                other => PhysicalPlan::Shuffle {
                    explain_meta,
                    child: Box::new(other),
                },
            }
        }
        PhysicalPlan::Distinct {
            keys,
            fields,
            names,
            child,
        } => PhysicalPlan::Distinct {
            keys,
            fields,
            names,
            child: Box::new(push_into(*child, conjuncts, is, current_db, aliases)),
        },
        PhysicalPlan::HashJoin {
            explain_meta: ExplainMeta {
                info: join_info, ..
            },
            mut tp,
            left,
            right,
            left_table,
            right_table,
            on,
            not_in,
            in_rewrite,
        } => {
            // A chained join (`a LJ b LJ c`) carries only the *last* join's
            // sides in `left_table` / `right_table`; a preserved-side filter
            // (`a.x = 1`) therefore has to be matched against every table in
            // the subtree, or it would stay (unpushed) above the join.
            let mut left_tables = std::collections::HashSet::new();
            left_tables.insert(left_table.to_ascii_lowercase());
            collect_join_tables(&left, &mut left_tables);
            let mut right_tables = std::collections::HashSet::new();
            right_tables.insert(right_table.to_ascii_lowercase());
            collect_join_tables(&right, &mut right_tables);
            let left_cols = table_columns_of(is, current_db, &left_tables, aliases);
            let right_cols = table_columns_of(is, current_db, &right_tables, aliases);
            let left_nulls = matches!(tp, JoinType::RightOuter);
            let mut left_preds = Vec::new();
            let mut right_preds = Vec::new();
            let mut residual = Vec::new();
            let mut null_supplying = Vec::new();
            for expr in conjuncts {
                match classify_subtree(
                    &expr,
                    &left_tables,
                    &right_tables,
                    &left_cols,
                    &right_cols,
                    tp,
                ) {
                    Side::Left => left_preds.push(expr),
                    Side::Right => right_preds.push(expr),
                    Side::NullSupplying => null_supplying.push(expr),
                    Side::Residual => residual.push(expr),
                }
            }
            // TiDB `PredicatePushDown`: a null-rejecting predicate on the
            // null-supplying side of an outer join simplifies it to an inner
            // join; anything else must stay above the join (pushing it into the
            // null-padded side would drop matched rows).
            if matches!(tp, JoinType::LeftOuter | JoinType::RightOuter)
                && !null_supplying.is_empty()
            {
                for expr in std::mem::take(&mut null_supplying) {
                    if null_rejecting(&expr) {
                        tp = JoinType::Inner;
                        if left_nulls {
                            left_preds.push(expr);
                        } else {
                            right_preds.push(expr);
                        }
                    } else {
                        residual.push(expr);
                    }
                }
            } else if !null_supplying.is_empty() {
                // Not reachable today (only outer joins classify a side this
                // way); keep the predicates above the join to stay correct.
                residual.extend(std::mem::take(&mut null_supplying));
            }
            // TiDB `outerJoinPropConst` (`propagateColumnEQ`): an equality
            // join key on a LEFT/RIGHT outer join lets a mixed WHERE predicate
            // be mirrored onto the null-supplying side by substituting the
            // preserved-side key column. Matched rows share the key, and the
            // null-supplying side's unmatched rows never survive the join, so
            // the copy can filter that inner input before probing.
            if matches!(tp, JoinType::LeftOuter | JoinType::RightOuter) && !residual.is_empty() {
                let left_map = column_owners(&left_tables, is, current_db, aliases);
                let right_map = column_owners(&right_tables, is, current_db, aliases);
                let mut derived: Vec<(bool, ExprNode)> = Vec::new();
                for key in on.split_cnf() {
                    let ExprNode::Binary(bin) = &key else {
                        continue;
                    };
                    if bin.op != Op::Eq {
                        continue;
                    }
                    let (ExprNode::Column(a), ExprNode::Column(b)) =
                        (bin.left.as_ref(), bin.right.as_ref())
                    else {
                        continue;
                    };
                    let a_left = owner_of(a.table.as_deref(), &a.name, &left_map, &left_tables);
                    let b_right = owner_of(b.table.as_deref(), &b.name, &right_map, &right_tables);
                    let a_right = owner_of(a.table.as_deref(), &a.name, &right_map, &right_tables);
                    let b_left = owner_of(b.table.as_deref(), &b.name, &left_map, &left_tables);
                    // (preserved column, null-supplying column)
                    let mut pairs: Vec<(&ColumnNameExpr, &ColumnNameExpr, String, String)> =
                        Vec::new();
                    match tp {
                        JoinType::RightOuter => {
                            if let (Some(l), Some(r)) = (a_left.as_ref(), b_right.as_ref()) {
                                pairs.push((b, a, r.clone(), l.clone()));
                            }
                            if let (Some(l), Some(r)) = (b_left.as_ref(), a_right.as_ref()) {
                                pairs.push((a, b, r.clone(), l.clone()));
                            }
                        }
                        JoinType::LeftOuter => {
                            if let (Some(l), Some(r)) = (a_left.as_ref(), b_right.as_ref()) {
                                pairs.push((a, b, l.clone(), r.clone()));
                            }
                            if let (Some(l), Some(r)) = (b_left.as_ref(), a_right.as_ref()) {
                                pairs.push((b, a, l.clone(), r.clone()));
                            }
                        }
                        _ => {}
                    }
                    for (pres, supply, pres_owner, supply_owner) in pairs {
                        for expr in &residual {
                            if !mirror_predicate_collation_compatible(
                                expr,
                                &pres_owner,
                                &pres.name,
                                &supply_owner,
                                &supply.name,
                                is,
                                current_db,
                                aliases,
                            ) {
                                continue;
                            }
                            let Some(mirrored) = mirror_outer_join_predicate(
                                expr,
                                &pres_owner,
                                &pres.name,
                                &supply_owner,
                                &supply.name,
                            ) else {
                                continue;
                            };
                            let target_left = matches!(tp, JoinType::RightOuter);
                            let side = resolve_conjunct_side(
                                &mirrored,
                                &left_map,
                                &right_map,
                                &left_tables,
                                &right_tables,
                            );
                            let is_target = matches!(
                                (&side, target_left),
                                (Some(Side::Left), true) | (Some(Side::Right), false)
                            );
                            if is_target {
                                derived.push((target_left, mirrored));
                            }
                        }
                    }
                }
                for (target_left, expr) in derived {
                    let text = expr.restore_string();
                    let target = if target_left {
                        &mut left_preds
                    } else {
                        &mut right_preds
                    };
                    if !target.iter().any(|p| p.restore_string() == text) {
                        target.push(expr);
                    }
                }
            }
            // Comma joins (`FROM a, b WHERE a.x = b.x`) plan as CARTESIAN until
            // the WHERE equality becomes the join key. Split remaining
            // conjuncts by the tables owned by each subtree: cross-side column
            // equalities attach to this join (`inner join, equal:[…]`), and
            // single-side conjuncts descend to where they belong.
            let mut tp = tp;
            let mut on = on;
            if matches!(tp, JoinType::Inner | JoinType::Cross) {
                let left_map = column_owners(&left_tables, is, current_db, aliases);
                let right_map = column_owners(&right_tables, is, current_db, aliases);
                // `ON code = id` (no qualifier): bind each column to the input
                // that owns it so the equality is recognized as the hash key.
                if let Some(qualified) =
                    qualify_join_on_columns(&on, &left_map, &right_map, &left_tables, &right_tables)
                {
                    on = qualified;
                }
                let mut keep = Vec::new();
                // TiDB `pushDownPredicatesForJoin` promotes *every* cross-table
                // equality into the join keys (`HashJoin equal:[eq(…)
                // eq(…)]`); inner joins are filter-equivalent, so promoting
                // more keys only tightens the estimate. The executor hashes on
                // the first key and applies the rest as residual conditions.
                let mut on_keys: Vec<ExprNode> = if is_true_expr(&on) {
                    Vec::new()
                } else {
                    on.split_cnf()
                };
                for expr in residual {
                    match resolve_conjunct_side(
                        &expr,
                        &left_map,
                        &right_map,
                        &left_tables,
                        &right_tables,
                    ) {
                        Some(Side::Left) => left_preds.push(expr),
                        Some(Side::Right) => right_preds.push(expr),
                        Some(Side::Residual) | Some(Side::NullSupplying) | None => {
                            if let Some(key) = qualify_cross_equality(
                                &expr,
                                &left_map,
                                &right_map,
                                &left_tables,
                                &right_tables,
                            ) {
                                // The hash key compares raw datums, while a
                                // residual `Selection` applies MySQL coercion
                                // (`int = bit`): only promote a type-identical
                                // key, else the join would drop matching rows.
                                if !same_join_key_type(&key, is, current_db, aliases) {
                                    keep.push(key);
                                } else {
                                    // CROSS JOIN's placeholder `ON TRUE` gives
                                    // way to the equality keys.
                                    on_keys.push(key);
                                    tp = JoinType::Inner;
                                }
                            } else if matches!(tp, JoinType::Inner | JoinType::Cross)
                                && references_both_join_sides(
                                    &expr,
                                    &left_map,
                                    &right_map,
                                    &left_tables,
                                    &right_tables,
                                )
                            {
                                // TiDB `DeriveOtherConditions`: a cross-side
                                // non-equality is part of the hash join's
                                // `other cond` (`in(t1.c, t2.c, t2.d)`), not a
                                // Selection above the join.
                                on_keys.push(expr);
                            } else {
                                keep.push(expr);
                            }
                        }
                    }
                }
                on = ExprNode::compose_cnf(on_keys.clone()).unwrap_or(on);
                // TiDB `pushDownPredicatesForJoin`: an inner-join equality key
                // makes single-side predicates derivable on the other side
                // (`t1.c1 > k` ⇒ `t2.c1 > k` when `t1.c1 = t2.c1`).
                if matches!(tp, JoinType::Inner) && !is_true_expr(&on) {
                    let (dl, dr) = derive_equal_cond_preds(
                        &on,
                        &left_map,
                        &right_map,
                        &left_tables,
                        &right_tables,
                        &left_table,
                        &right_table,
                        is_single_table_subtree(&left),
                        is_single_table_subtree(&right),
                        &left_preds,
                        &right_preds,
                        is,
                        current_db,
                        aliases,
                    );
                    left_preds.extend(dl);
                    right_preds.extend(dr);
                }
                // TiDB `DeriveOtherConditions`: a cross-side comparison in the
                // ON / residual (`lt(t1.c_str, t2.c_str)`) rejects NULLs on each
                // side, so push `not(isnull(col))` into the children.
                if matches!(tp, JoinType::Inner) {
                    let mut others = keep.clone();
                    for item in on.split_cnf() {
                        if let ExprNode::Binary(bin) = &item
                            && bin.op == Op::Eq
                            && matches!(
                                (bin.left.as_ref(), bin.right.as_ref()),
                                (ExprNode::Column(_), ExprNode::Column(_))
                            )
                        {
                            continue;
                        }
                        if !is_true_expr(&item) {
                            others.push(item);
                        }
                    }
                    let (dl, dr) = derive_other_not_null(
                        &others,
                        &left_map,
                        &right_map,
                        &left_table,
                        &right_table,
                        is,
                        current_db,
                    );
                    left_preds.extend(dl);
                    right_preds.extend(dr);
                }
                // TiDB `PropagateConstant` (`propagateColumnEQ`): every
                // single-side predicate is mirrored across an equality key with
                // the key column substituted. A mirror that reads both inputs
                // cannot descend into either child, so it becomes part of the
                // join's `other cond`.
                let mut mirrors: Vec<ExprNode> = Vec::new();
                let mut extra_left: Vec<ExprNode> = Vec::new();
                let mut extra_right: Vec<ExprNode> = Vec::new();
                for key in &on_keys {
                    let ExprNode::Binary(bin) = key else { continue };
                    if bin.op != Op::Eq {
                        continue;
                    }
                    let (ExprNode::Column(a), ExprNode::Column(b)) =
                        (bin.left.as_ref(), bin.right.as_ref())
                    else {
                        continue;
                    };
                    let a_left = owner_of(a.table.as_deref(), &a.name, &left_map, &left_tables);
                    let b_right = owner_of(b.table.as_deref(), &b.name, &right_map, &right_tables);
                    let b_left = owner_of(b.table.as_deref(), &b.name, &left_map, &left_tables);
                    let a_right = owner_of(a.table.as_deref(), &a.name, &right_map, &right_tables);
                    // (source column, target column, source alias, target
                    // alias, predicates on the source side, source is left).
                    #[allow(clippy::type_complexity)]
                    let mut sides: Vec<(
                        &str,
                        &str,
                        String,
                        String,
                        &Vec<ExprNode>,
                        bool,
                    )> = Vec::new();
                    // Self-join (`t1.col = t2.col`): the key columns carry the
                    // same name (and the same base-table qualifier), so their
                    // side is resolved by each input's alias instead.
                    if a.name.eq_ignore_ascii_case(&b.name)
                        && let (Some(l_alias), Some(r_alias)) = (
                            owner_of(None, &a.name, &left_map, &left_tables),
                            owner_of(None, &b.name, &right_map, &right_tables),
                        )
                    {
                        sides.push((
                            &a.name,
                            &b.name,
                            l_alias.clone(),
                            r_alias.clone(),
                            &left_preds,
                            true,
                        ));
                        sides.push((&b.name, &a.name, r_alias, l_alias, &right_preds, false));
                    }
                    if let (Some(from_alias), Some(to_alias)) = (a_left, b_right) {
                        sides.push((&a.name, &b.name, from_alias, to_alias, &left_preds, true))
                    }
                    if let (Some(from_alias), Some(to_alias)) = (a_right, b_left) {
                        sides.push((&a.name, &b.name, from_alias, to_alias, &right_preds, false))
                    }
                    for (from, to, from_alias, to_alias, preds, source_left) in sides {
                        for pred in preds {
                            if !mirror_predicate_collation_compatible(
                                pred,
                                &from_alias,
                                from,
                                &to_alias,
                                to,
                                is,
                                current_db,
                                aliases,
                            ) {
                                continue;
                            }
                            let Some(mirrored) =
                                mirror_predicate_across_key(pred, from, to, &from_alias, &to_alias)
                            else {
                                continue;
                            };
                            let text = mirrored.restore_string();
                            if !references_both_join_sides(
                                &mirrored,
                                &left_map,
                                &right_map,
                                &left_tables,
                                &right_tables,
                            ) {
                                // TiDB `propagateColumnEQ` appends the copy to
                                // the *other* side's conditions, so it descends
                                // into that child (e.g. an IN list mirrored
                                // across `t1.col = t2.col`).
                                let target_left = !source_left;
                                if !mirrored_contains_in_list(&mirrored) {
                                    continue;
                                }
                                match resolve_conjunct_side(
                                    &mirrored,
                                    &left_map,
                                    &right_map,
                                    &left_tables,
                                    &right_tables,
                                ) {
                                    Some(Side::Left) if target_left => {
                                        if !left_preds.iter().any(|p| p.restore_string() == text)
                                            && !extra_left
                                                .iter()
                                                .any(|p| p.restore_string() == text)
                                        {
                                            extra_left.push(mirrored);
                                        }
                                    }
                                    Some(Side::Right)
                                        if !target_left
                                            && !right_preds
                                                .iter()
                                                .any(|p| p.restore_string() == text)
                                            && !extra_right
                                                .iter()
                                                .any(|p| p.restore_string() == text) =>
                                    {
                                        extra_right.push(mirrored);
                                    }
                                    _ => {}
                                }
                                continue;
                            }
                            if mirrors.iter().any(|m| m.restore_string() == text)
                                || on_keys.iter().any(|k| k.restore_string() == text)
                            {
                                continue;
                            }
                            mirrors.push(mirrored);
                        }
                    }
                }
                left_preds.extend(extra_left);
                right_preds.extend(extra_right);
                on_keys.extend(mirrors);
                on = ExprNode::compose_cnf(on_keys).unwrap_or(on);
                residual = keep;
            }
            wrap_residual(
                PhysicalPlan::HashJoin {
                    not_in,
                    in_rewrite,
                    tp,
                    left: Box::new(push_into(*left, left_preds, is, current_db, aliases)),
                    right: Box::new(push_into(*right, right_preds, is, current_db, aliases)),
                    left_table,
                    right_table,
                    on,

                    explain_meta: ExplainMeta {
                        info: join_info,
                        join_est: None,
                        ..Default::default()
                    },
                },
                residual,
            )
        }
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
        } if inline => {
            // Empty columns: seed names match CTE outputs. Still rebind the
            // CTE/alias qualifier onto the seed's base table so a MERGE-inlined
            // `WHERE cte.a < 18` becomes `tc.a < 18` inside the cop Selection
            // (`TestCTEMergeHint`), not a leftover `cte.a` conjunct.
            if columns.is_empty() {
                let seed_table = seed_scan_table(&seed);
                let conjuncts = if let Some(table) = seed_table.as_deref() {
                    conjuncts
                        .into_iter()
                        .map(|conjunct| {
                            super::planbuilder::rebind_table_qualifier(&conjunct, &name, table)
                                .or_else(|| {
                                    alias.as_deref().and_then(|alias| {
                                        super::planbuilder::rebind_table_qualifier(
                                            &conjunct, alias, table,
                                        )
                                    })
                                })
                                .unwrap_or(conjunct)
                        })
                        .collect()
                } else {
                    conjuncts
                };
                return PhysicalPlan::CTE {
                    name,
                    alias,
                    columns,
                    seed: Box::new(push_into(*seed, conjuncts, is, current_db, aliases)),
                    recursive_plan,
                    inline,
                    recursive,
                    limit,
                    offset,
                };
            }
            let seed_table = seed_scan_table(&seed);
            let flat_seed = seed_table.as_deref().is_some_and(|table| {
                seed_is_direct_scan_columns(&seed)
                    && is
                        .and_then(|is| is.table_by_name(current_db, table))
                        .is_some_and(|info| {
                            !columns.is_empty()
                                && columns.iter().all(|name| {
                                    info.columns
                                        .iter()
                                        .any(|column| column.name.o().eq_ignore_ascii_case(name))
                                })
                        })
            });
            let mut onto_seed: Vec<ExprNode> = Vec::new();
            let mut residual: Vec<ExprNode> = Vec::new();
            let mut already_pushed: Vec<String> = Vec::new();
            collect_pushed_filters(&seed, &mut already_pushed);
            for conjunct in conjuncts {
                let table = seed_table.as_deref().unwrap_or_default();
                let rebound = if flat_seed {
                    super::planbuilder::rebind_table_qualifier(&conjunct, &name, table).or_else(
                        || {
                            alias.as_deref().and_then(|alias| {
                                super::planbuilder::rebind_table_qualifier(&conjunct, alias, table)
                            })
                        },
                    )
                } else {
                    None
                };
                match rebound {
                    Some(rebound) if references_only_seed_columns(&rebound, table, &columns) => {
                        if !already_pushed
                            .iter()
                            .any(|have| have == &rebound.restore_string().to_ascii_lowercase())
                        {
                            onto_seed.push(rebound);
                        }
                    }
                    _ => residual.push(conjunct),
                }
            }
            let seed = Box::new(push_into(*seed, onto_seed, is, current_db, aliases));
            wrap_residual(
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
                },
                residual,
            )
        }
        // An empty plan folds away its filters (TiDB TableDual rows:0).
        PhysicalPlan::TableDual { row_count: 0 } => PhysicalPlan::TableDual { row_count: 0 },
        // TiDB pushes equality ranges into the infoschema memory table and
        // prints them on the scan (`table_name:["t1"]`); the 10000-row
        // estimate stays, and answered conjuncts leave no `Selection`.
        PhysicalPlan::InfoSchema {
            table,
            explain_meta,
            ranges: already,
            patterns: already_patterns,
            skip_rows: prior_skip_rows,
        } => {
            let pushed = explain_meta.info;
            // TiDB folds `LIKE` / `RLIKE` predicates over infoschema columns
            // into the memory table as `<col>_pattern:[…]`: no `Selection`
            // remains and the 10000-row scan estimate stays.
            let (conjuncts, mut patterns) = split_mem_table_patterns(&table, conjuncts);
            patterns.extend(already_patterns);
            // Cluster / metrics / inspection extractors fold time-range and
            // equality filters into MemTableScan operator info (TiDB).
            let extracted = if super::memtable_extractor::is_metrics_pushed(pushed.as_deref())
                || matches!(
                    table.to_ascii_lowercase().as_str(),
                    "cluster_log"
                        | "slow_query"
                        | "cluster_config"
                        | "inspection_result"
                        | "inspection_rules"
                        | "table_storage_stats"
                        | "inspection_summary"
                        | "tiflash_tables"
                        | "tiflash_segments"
                        | "up"
                        | "tidb_query_duration"
                        | "tables"
                        | "statistics"
                        | "key_column_usage"
                        | "referential_constraints"
                ) {
                let folded: Vec<_> = conjuncts
                    .iter()
                    .cloned()
                    .map(|c| super::memtable_extractor::fold_database_consts(c, current_db))
                    .collect();
                Some(super::memtable_extractor::extract_memtable_predicates(
                    &table, folded,
                ))
            } else {
                None
            };
            if let Some(extracted) = extracted {
                let mut text = if extracted.replace_pushed {
                    String::new()
                } else {
                    pushed.unwrap_or_default()
                };
                if !extracted.parts.is_empty() {
                    text = merge_memtable_pushed_parts(&text, &extracted.parts);
                }
                let mut ranges = already;
                ranges.extend(extracted.ranges);
                ranges.sort();
                ranges.dedup();
                if !patterns.is_empty() {
                    let mut parts = mem_table_pattern_parts(&patterns);
                    // Extractor equality ranges print before the patterns.
                    if !text.is_empty() {
                        let mut merged = text;
                        merged.push_str(", ");
                        merged.push_str(&parts.join(", "));
                        text = merged;
                    } else {
                        text = std::mem::take(&mut parts).join(", ");
                    }
                }
                patterns.sort();
                patterns.dedup_by(|a, b| a == b);
                return wrap_residual(
                    PhysicalPlan::InfoSchema {
                        table,
                        ranges,
                        patterns,
                        skip_rows: extracted.skip_rows,
                        explain_meta: super::physical_plans::ExplainMeta {
                            info: (!text.is_empty()).then_some(text),
                            ..Default::default()
                        },
                    },
                    extracted.residual,
                );
            }
            // A range can only answer a predicate on a column the memory table
            // actually exposes; anything else stays above as a `Selection`.
            let columns = sealdb_infoschema::tables::virtual_columns(&table);
            let mut ranges: Vec<(String, String)> = already;
            let mut residual = Vec::new();
            for conjunct in conjuncts {
                match mem_table_range(&conjunct) {
                    Some((column, values))
                        if columns.iter().any(|c| c.eq_ignore_ascii_case(&column))
                            || super::explain::mem_table_column_index(&table, &column)
                                .is_some() =>
                    {
                        ranges.extend(values.into_iter().map(|v| (column.clone(), v)));
                    }
                    _ => residual.push(mark_mem_table_like_ci(conjunct, &columns)),
                }
            }
            ranges.sort();
            ranges.dedup();
            let mut text = pushed.unwrap_or_default();
            if !ranges.is_empty() {
                let mut attached: Vec<String> = Vec::new();
                let mut i = 0;
                while i < ranges.len() {
                    let column = ranges[i].0.clone();
                    let mut values = Vec::new();
                    while i < ranges.len() && ranges[i].0 == column {
                        values.push(format!("\"{}\"", ranges[i].1));
                        i += 1;
                    }
                    // STATEMENTS_SUMMARY spells its digest range `digests: […]`.
                    let (label, sep) =
                        if table.eq_ignore_ascii_case("statements_summary") && column == "digest" {
                            ("digests".to_string(), ": ")
                        } else {
                            (column, ":")
                        };
                    attached.push(format!("{label}{sep}[{}]", values.join(",")));
                }
                if !text.is_empty() {
                    text.push_str(", ");
                }
                text.push_str(&attached.join(", "));
            }
            if !patterns.is_empty() {
                let parts = mem_table_pattern_parts(&patterns);
                if !text.is_empty() {
                    text.push_str(", ");
                }
                text.push_str(&parts.join(", "));
            }
            patterns.sort();
            patterns.dedup_by(|a, b| a == b);
            wrap_residual(
                PhysicalPlan::InfoSchema {
                    table,
                    ranges,
                    patterns,
                    skip_rows: prior_skip_rows,
                    explain_meta: super::physical_plans::ExplainMeta {
                        info: (!text.is_empty()).then_some(text),
                        ..Default::default()
                    },
                },
                residual,
            )
        }
        // An empty MergeJoin (both inputs are `TableDual rows:0`, e.g. an
        // indexed `col != NULL`) has no rows to filter: the `NULL` comparison
        // already rejected everything, so no residual Selection survives.
        PhysicalPlan::MergeJoin {
            tp,
            left,
            right,
            left_table,
            right_table,
            explain_meta:
                ExplainMeta {
                    info,
                    merge_left_key: left_key,
                    merge_right_key: right_key,
                    join_est: est_rows,
                    ..
                },
            on,
        } if matches!(left.as_ref(), PhysicalPlan::TableDual { row_count: 0 })
            && matches!(right.as_ref(), PhysicalPlan::TableDual { row_count: 0 })
            && conjuncts.iter().all(|c| {
                c.ne_column_const()
                    .is_some_and(|(_, value)| value.is_null())
            }) =>
        {
            PhysicalPlan::MergeJoin {
                tp,
                left,
                right,
                left_table,
                right_table,
                explain_meta: ExplainMeta {
                    info,
                    merge_left_key: left_key,
                    merge_right_key: right_key,
                    join_est: est_rows,
                    ..Default::default()
                },
                on,
            }
        }
        // MergeJoin predicate pushdown: join keys fold WHERE copies; inner
        // joins push single-side filters; outer joins simplify to inner on a
        // null-rejecting null-supplying predicate and mirror WHERE predicates
        // across the join key (`PropagateConstant`).
        PhysicalPlan::MergeJoin {
            mut tp,
            left,
            right,
            left_table,
            right_table,
            explain_meta:
                ExplainMeta {
                    info,
                    merge_left_key: left_key,
                    merge_right_key: right_key,
                    ..
                },
            on,
        } => {
            let outer_tp = tp;
            let mut left_tables = std::collections::HashSet::new();
            left_tables.insert(left_table.to_ascii_lowercase());
            collect_join_tables(&left, &mut left_tables);
            let mut right_tables = std::collections::HashSet::new();
            right_tables.insert(right_table.to_ascii_lowercase());
            collect_join_tables(&right, &mut right_tables);
            let left_cols = table_columns_of(is, current_db, &left_tables, aliases);
            let right_cols = table_columns_of(is, current_db, &right_tables, aliases);
            let left_map = column_owners(&left_tables, is, current_db, aliases);
            let right_map = column_owners(&right_tables, is, current_db, aliases);
            let key_items: Vec<String> = on
                .split_cnf_all()
                .iter()
                .map(|item| item.restore_string())
                .collect();
            let left_single = is_single_table_subtree(&left);
            let right_single = is_single_table_subtree(&right);
            let mut left_preds = Vec::new();
            let mut right_preds = Vec::new();
            let mut residual = Vec::new();
            let mut null_supplying = Vec::new();
            for expr in conjuncts {
                if matches!(tp, JoinType::Inner | JoinType::Cross)
                    && key_items.iter().any(|key| *key == expr.restore_string())
                {
                    continue;
                }
                match classify_subtree(
                    &expr,
                    &left_tables,
                    &right_tables,
                    &left_cols,
                    &right_cols,
                    tp,
                ) {
                    Side::Left if left_single => left_preds.push(expr),
                    Side::Right if right_single => right_preds.push(expr),
                    Side::NullSupplying => null_supplying.push(expr),
                    Side::Left | Side::Right | Side::Residual => residual.push(expr),
                }
            }
            // A null-rejecting predicate on the null-supplying side turns the
            // outer join into an inner join and can descend into that side.
            let mut simplified_supply = Vec::new();
            if matches!(outer_tp, JoinType::LeftOuter | JoinType::RightOuter) {
                let left_nulls = matches!(outer_tp, JoinType::RightOuter);
                for expr in std::mem::take(&mut null_supplying) {
                    if null_rejecting(&expr) {
                        tp = JoinType::Inner;
                        if left_nulls {
                            left_preds.push(expr.clone());
                        } else {
                            right_preds.push(expr.clone());
                        }
                        simplified_supply.push(expr);
                    } else {
                        residual.push(expr);
                    }
                }
            } else if !null_supplying.is_empty() {
                residual.extend(std::mem::take(&mut null_supplying));
            }
            // Equijoin key pairs `(preserved_owner, preserved_col,
            // supplying_owner, supplying_col)`.
            let mut outer_pairs: Vec<(String, String, String, String)> = Vec::new();
            if matches!(outer_tp, JoinType::LeftOuter | JoinType::RightOuter) {
                for key in on.split_cnf_all() {
                    let ExprNode::Binary(bin) = &key else {
                        continue;
                    };
                    if bin.op != Op::Eq {
                        continue;
                    }
                    let (ExprNode::Column(a), ExprNode::Column(b)) =
                        (bin.left.as_ref(), bin.right.as_ref())
                    else {
                        continue;
                    };
                    let a_left = owner_of(a.table.as_deref(), &a.name, &left_map, &left_tables);
                    let b_right = owner_of(b.table.as_deref(), &b.name, &right_map, &right_tables);
                    let a_right = owner_of(a.table.as_deref(), &a.name, &right_map, &right_tables);
                    let b_left = owner_of(b.table.as_deref(), &b.name, &left_map, &left_tables);
                    if matches!(outer_tp, JoinType::LeftOuter) {
                        if let (Some(l), Some(r)) = (a_left.as_ref(), b_right.as_ref()) {
                            outer_pairs.push((
                                l.clone(),
                                a.name.clone(),
                                r.clone(),
                                b.name.clone(),
                            ));
                        }
                        if let (Some(l), Some(r)) = (b_left.as_ref(), a_right.as_ref()) {
                            outer_pairs.push((
                                l.clone(),
                                b.name.clone(),
                                r.clone(),
                                a.name.clone(),
                            ));
                        }
                    } else {
                        if let (Some(l), Some(r)) = (a_left.as_ref(), b_right.as_ref()) {
                            outer_pairs.push((
                                r.clone(),
                                b.name.clone(),
                                l.clone(),
                                a.name.clone(),
                            ));
                        }
                        if let (Some(l), Some(r)) = (b_left.as_ref(), a_right.as_ref()) {
                            outer_pairs.push((
                                r.clone(),
                                a.name.clone(),
                                l.clone(),
                                b.name.clone(),
                            ));
                        }
                    }
                }
            }
            let target_left = matches!(outer_tp, JoinType::RightOuter);
            if matches!(outer_tp, JoinType::LeftOuter | JoinType::RightOuter) {
                // Residual WHERE predicates that only reference the
                // null-supplying side after substituting the preserved join
                // key column can be pushed into that input.
                for expr in &residual {
                    for (pres_owner, pres_col, supply_owner, supply_col) in &outer_pairs {
                        let Some(mirrored) = mirror_outer_join_predicate(
                            expr,
                            pres_owner,
                            pres_col,
                            supply_owner,
                            supply_col,
                        ) else {
                            continue;
                        };
                        let target = resolve_conjunct_side(
                            &mirrored,
                            &left_map,
                            &right_map,
                            &left_tables,
                            &right_tables,
                        );
                        let goes_left = matches!(target, Some(Side::Left));
                        let goes_right = matches!(target, Some(Side::Right));
                        if (goes_left && target_left) || (goes_right && !target_left) {
                            let text = mirrored.restore_string();
                            let dest = if target_left {
                                &mut left_preds
                            } else {
                                &mut right_preds
                            };
                            if !dest.iter().any(|p| p.restore_string() == text) {
                                dest.push(mirrored);
                            }
                        }
                    }
                }
                // A null-supplying predicate that simplified the join to
                // inner also mirrors back to the preserved side; the preserved
                // key needs `not(isnull(key))` once the join is inner.
                if matches!(tp, JoinType::Inner) {
                    use sealdb_parser::ast::expressions::{
                        ColumnNameExpr as Col, IsNullExpr as IsNull, UnaryOpExpr as Unary,
                    };
                    for expr in &simplified_supply {
                        for (pres_owner, pres_col, supply_owner, supply_col) in &outer_pairs {
                            let Some(mirrored) = mirror_outer_join_predicate(
                                expr,
                                supply_owner,
                                supply_col,
                                pres_owner,
                                pres_col,
                            ) else {
                                continue;
                            };
                            let target = resolve_conjunct_side(
                                &mirrored,
                                &left_map,
                                &right_map,
                                &left_tables,
                                &right_tables,
                            );
                            let goes_left = matches!(target, Some(Side::Left));
                            let goes_right = matches!(target, Some(Side::Right));
                            if !((goes_left && !target_left) || (goes_right && target_left)) {
                                continue;
                            }
                            let dest = if goes_left {
                                &mut left_preds
                            } else {
                                &mut right_preds
                            };
                            let not_null = ExprNode::Unary(Unary {
                                op: Op::Not,
                                expr: Box::new(ExprNode::IsNull(IsNull {
                                    expr: Box::new(ExprNode::Column(Col {
                                        corr_agg_placeholder: false,
                                        schema: None,
                                        table: Some(pres_owner.clone()),
                                        name: pres_col.clone(),
                                    })),
                                    not: false,
                                })),
                            });
                            let nullable = statement_table_info(is, current_db, pres_owner)
                                .and_then(|ti| {
                                    ti.columns
                                        .iter()
                                        .find(|c| c.name.o().eq_ignore_ascii_case(pres_col))
                                        .map(|c| {
                                            c.field_type.flag
                                                & sealdb_types::field_type::NOT_NULL_FLAG
                                                == 0
                                        })
                                })
                                .unwrap_or(true);
                            if nullable
                                && !dest
                                    .iter()
                                    .any(|p| p.restore_string() == not_null.restore_string())
                            {
                                dest.push(not_null);
                            }
                            let text = mirrored.restore_string();
                            if !dest.iter().any(|p| p.restore_string() == text) {
                                dest.push(mirrored);
                            }
                        }
                    }
                }
            }
            let mut new_info = info;
            if tp != outer_tp
                && matches!(tp, JoinType::Inner)
                && let Some(text) = new_info.as_mut()
            {
                if text.starts_with("left outer join") {
                    *text = text.replacen("left outer join", "inner join", 1);
                } else if text.starts_with("right outer join") {
                    *text = text.replacen("right outer join", "inner join", 1);
                }
            }
            let plan = PhysicalPlan::MergeJoin {
                tp,
                left: Box::new(push_into(*left, left_preds, is, current_db, aliases)),
                right: Box::new(push_into(*right, right_preds, is, current_db, aliases)),
                left_table,
                right_table,
                explain_meta: ExplainMeta {
                    info: new_info,
                    merge_left_key: left_key,
                    merge_right_key: right_key,
                    join_est: None,
                    ..Default::default()
                },
                on,
            };
            wrap_residual(plan, residual)
        }
        other => wrap_residual(other, conjuncts),
    }
}

/// Resolve the table metadata of a plan's scan node. A statement may join
/// tables from another database (`FROM other_db.t`), and the scan node only
/// keeps the bare table name, so the database comes from the statement scope.
fn statement_table_info<'a>(
    is: Option<&'a InfoSchema>,
    current_db: &str,
    table: &str,
) -> Option<&'a sealdb_meta::model::table::TableInfo> {
    let is = is?;
    let db =
        super::planbuilder::statement_table_db(table).unwrap_or_else(|| current_db.to_string());
    // The plan keeps the SQL alias (`FROM t tmp` → `table:tmp`), while the
    // ranger needs the base table definition to build the index seek.
    let physical = super::planbuilder::explain_physical_table(table);
    is.table_by_name(&db, physical.as_deref().unwrap_or(table))
}

fn pk_eq_handle(
    is: Option<&InfoSchema>,
    current_db: &str,
    table: &str,
    conjuncts: &[ExprNode],
) -> Option<i64> {
    if conjuncts.len() != 1 {
        return None;
    }
    let (col, value) = conjuncts[0].eq_column_const()?;
    let info = statement_table_info(is, current_db, table)?;
    if !info.pk_is_handle {
        return None;
    }
    let handle = info.handle_column()?;
    if !handle.name.o().eq_ignore_ascii_case(&col) {
        return None;
    }
    match value {
        Datum::I64(v) => Some(v),
        Datum::U64(v) => Some(v as i64),
        Datum::Bytes(b) => std::str::from_utf8(&b).ok()?.trim().parse().ok(),
        _ => None,
    }
}

/// TiDB pushes a predicate into cop only when every function has a cop
/// implementation (`pkg/expression/infer_pushdown.go` `scalarExprSupportedByTiKV`,
/// mirrored as a closed allowlist in [`super::cop_pushdown`]).
/// `tidb_shard` is evaluated by TiDB alone, so a predicate that mentions it
/// stays a root `Selection` (`explain_shard_index`).
///
/// An `ENUM` / `SET` column reaches the coprocessor through an implicit
/// `cast_enum` (`cast(col, double)` / `cast(col, var_string)`), so a
/// blacklisted `enum` row keeps every predicate over such a column on the TiDB
/// side — even a plain `gt(b, 1)`.
pub(crate) fn cop_pushable(expr: &ExprNode, table: &str) -> bool {
    // `mysql.expr_pushdown_blacklist`: TiDB checks the expression's own
    // `ScalarFunction` name at every node of the conjunct, so a blacklisted
    // `lt` keeps the whole conjunct (and its children) on the tidb side.
    if super::blacklist::expr_node_pushdown_disabled(expr) {
        return false;
    }
    if super::blacklist::expr_pushdown_disabled("enum") && expr_references_enum_column(expr, table)
    {
        return false;
    }
    match expr {
        ExprNode::Func(func) => {
            let name = func.name.to_ascii_lowercase();
            // Binary-charset columns cannot evaluate regexp in coprocessor.
            if matches!(
                name.as_str(),
                "regexp_like" | "regexp_instr" | "regexp_substr" | "regexp_replace" | "regexp"
            ) && expr_references_binary_charset(expr, table)
            {
                return false;
            }
            super::cop_pushdown::function_pushable(func)
                && name != "tidb_shard"
                && func.args.iter().all(|arg| cop_pushable(arg, table))
        }
        ExprNode::Binary(bin) => cop_pushable(&bin.left, table) && cop_pushable(&bin.right, table),
        ExprNode::Unary(unary) => cop_pushable(&unary.expr, table),
        ExprNode::Cast(cast) => cop_pushable(&cast.expr, table),
        ExprNode::InList(list) => {
            cop_pushable(&list.expr, table)
                && list.list.iter().all(|item| cop_pushable(item, table))
        }
        ExprNode::Between(between) => {
            cop_pushable(&between.expr, table)
                && cop_pushable(&between.low, table)
                && cop_pushable(&between.high, table)
        }
        ExprNode::IsNull(is_null) => cop_pushable(&is_null.expr, table),
        ExprNode::Like(like) => {
            cop_pushable(&like.expr, table) && cop_pushable(&like.pattern, table)
        }
        // TiDB's coprocessor has no `case` scalar function: a `CASE` expression
        // keeps its whole conjunct on the tidb side (`index_advise` sizes the
        // root `Selection` with the 0.8 factor over the cop-filtered scan).
        ExprNode::Case(_) => false,
        _ => true,
    }
}

/// TiDB `LogicalSelection.CanPushDown` rejects a conjunct that mentions a
/// `VIRTUAL` generated column, so `SplitSelCondsWithVirtualColumn` keeps such a
/// condition on the tidb side as a root-task filter (`issue 30965`).
fn references_virtual_column(
    expr: &ExprNode,
    info: Option<&sealdb_meta::model::table::TableInfo>,
) -> bool {
    let Some(info) = info else {
        return false;
    };
    expr.referenced_columns().iter().any(|(_, name)| {
        info.columns.iter().any(|col| {
            col.name.o().eq_ignore_ascii_case(name)
                && col.generated_expr.is_some()
                && !col.generated_stored
        })
    })
}

/// True when an explicit `COLLATE` wrapper or columns with different
/// collations make a string `BETWEEN`'s three-way collation aggregation differ
/// from the pairwise `>=`/`<=` rewrite.
fn between_needs_collation_aggregation(
    value: &ExprNode,
    low: &ExprNode,
    high: &ExprNode,
    info: Option<&sealdb_meta::model::table::TableInfo>,
) -> bool {
    fn has_explicit_collate(expr: &ExprNode) -> bool {
        match expr {
            ExprNode::Func(f) => {
                f.name.eq_ignore_ascii_case("__collate") || f.args.iter().any(has_explicit_collate)
            }
            ExprNode::Binary(b) => has_explicit_collate(&b.left) || has_explicit_collate(&b.right),
            ExprNode::Unary(u) => has_explicit_collate(&u.expr),
            ExprNode::Cast(c) => has_explicit_collate(&c.expr),
            _ => false,
        }
    }
    if [value, low, high]
        .iter()
        .any(|expr| has_explicit_collate(expr))
    {
        return true;
    }
    let Some(info) = info else {
        return false;
    };
    let mut seen: Option<String> = None;
    for operand in [value, low, high] {
        for (_, name) in operand.referenced_columns() {
            let Some(col) = info
                .columns
                .iter()
                .find(|col| col.name.o().eq_ignore_ascii_case(&name))
            else {
                // The predicate references a column from another table (or a
                // derived source): this table's metadata cannot decide the
                // shared BETWEEN collation, so keep the node for the executor.
                return true;
            };
            let ft = &col.field_type;
            if ft.eval_type() != sealdb_types::field_type::EvalType::String {
                continue;
            }
            let identity = if ft.collate.is_empty() {
                format!("{}:default", ft.charset)
            } else {
                ft.collate.clone()
            };
            match &seen {
                None => seen = Some(identity),
                Some(current) if *current != identity => return true,
                Some(_) => {}
            }
        }
    }
    false
}

/// TiDB rewrites `BETWEEN` into `>=` / `<=` when the value and both bounds
/// share one comparison kind. Mixed kinds keep the single `between` node:
/// TiDB resolves one comparison type for all three operands
/// (`ResolveType4Between`), which two pairwise comparisons cannot reproduce
/// (`'b' BETWEEN enum_col AND 3`).
pub(crate) fn fold_homogeneous_between(
    expr: &ExprNode,
    info: Option<&sealdb_meta::model::table::TableInfo>,
) -> Option<ExprNode> {
    use sealdb_parser::ast::expressions::ExprNode as E;
    match expr {
        E::Between(b) => {
            // TiDB folds `ts BETWEEN 'a' AND 'b'` after coercing the string
            // endpoints to the column's temporal type, so the fold compares the
            // *coerced* kinds and prints them as datetime literals.
            let (low, high) = coerce_temporal_bounds(&b.expr, &b.low, &b.high, info)
                .unwrap_or_else(|| ((*b.low).clone(), (*b.high).clone()));
            let b = sealdb_parser::ast::expressions::BetweenExpr {
                expr: b.expr.clone(),
                low: Box::new(low),
                high: Box::new(high),
                not: b.not,
            };
            let b = &b;
            let kind = between_operand_kind(&b.expr, info);
            let is_bit_literal = |e: &ExprNode| {
                matches!(
                    e.unwrap_utf8mb4_literal(),
                    E::Value(v) if matches!(v.datum, Datum::Bit(_))
                )
            };
            if kind.is_none()
                || !between_bound_kind_matches(&b.low, info, kind, is_bit_literal)
                || !between_bound_kind_matches(&b.high, info, kind, is_bit_literal)
            {
                return None;
            }
            // A string `BETWEEN` aggregates the collation of all three operands
            // (`ResolveType4Between`), so two independent comparisons can pick
            // a different collation per pair when the operands disagree (e.g.
            // `latin1_bin BETWEEN 'B' AND utf8mb4_general_ci`). Keep the node
            // for the executor's collation resolution in that case.
            if kind == Some(sealdb_statistics::HistValueKind::Text)
                && between_needs_collation_aggregation(&b.expr, &b.low, &b.high, info)
            {
                return None;
            }
            // `NOT BETWEEN` rewrites to `a < low OR a > high` (same shared
            // comparison type), which is also what EXPLAIN and the estimates
            // assume.
            let (first_op, second_op, logic) = if b.not {
                (Op::Lt, Op::Gt, Op::LogicOr)
            } else {
                (Op::Ge, Op::Le, Op::LogicAnd)
            };
            let first = ExprNode::Binary(BinaryOpExpr {
                op: first_op,
                left: b.expr.clone(),
                right: b.low.clone(),
                single_cnf_item: false,
            });
            let second = ExprNode::Binary(BinaryOpExpr {
                op: second_op,
                left: b.expr.clone(),
                right: b.high.clone(),
                single_cnf_item: false,
            });
            Some(ExprNode::Binary(BinaryOpExpr {
                op: logic,
                left: Box::new(first),
                right: Box::new(second),
                single_cnf_item: false,
            }))
        }
        E::Unary(u) if u.op == Op::Not => {
            let E::Between(b) = u.expr.as_ref() else {
                return None;
            };
            if b.not {
                return None;
            }
            let negated = E::Between(sealdb_parser::ast::expressions::BetweenExpr {
                expr: b.expr.clone(),
                low: b.low.clone(),
                high: b.high.clone(),
                not: true,
            });
            fold_homogeneous_between(&negated, info)
        }
        E::Binary(b) if matches!(b.op, Op::LogicAnd | Op::LogicOr) => {
            let left = fold_homogeneous_between(&b.left, info);
            let right = fold_homogeneous_between(&b.right, info);
            if left.is_none() && right.is_none() {
                return None;
            }
            Some(ExprNode::Binary(BinaryOpExpr {
                op: b.op,
                left: Box::new(left.unwrap_or_else(|| (*b.left).clone())),
                right: Box::new(right.unwrap_or_else(|| (*b.right).clone())),
                single_cnf_item: b.single_cnf_item,
            }))
        }
        _ => None,
    }
}

/// Coerce string endpoints of a temporal `BETWEEN` to the column's type, as
/// TiDB's expression building does before the `ge`/`le` rewrite.
fn coerce_temporal_bounds(
    column: &ExprNode,
    low: &ExprNode,
    high: &ExprNode,
    info: Option<&sealdb_meta::model::table::TableInfo>,
) -> Option<(ExprNode, ExprNode)> {
    use sealdb_parser::ast::expressions::{ExprNode as E, ValueExpr};
    let E::Column(c) = column else {
        return None;
    };
    let info = info?;
    let col = info
        .columns
        .iter()
        .find(|col| col.name.o().eq_ignore_ascii_case(&c.name))?;
    let tp = col.field_type.tp;
    if !matches!(
        tp,
        sealdb_types::TYPE_DATE | sealdb_types::TYPE_DATETIME | sealdb_types::TYPE_TIMESTAMP
    ) {
        return None;
    }
    let coerce = |expr: &ExprNode| -> Option<ExprNode> {
        match expr {
            E::Value(ValueExpr {
                datum: sealdb_types::Datum::Time(_),
            }) => Some(expr.clone()),
            _ => crate::core::planbuilder::temporal_datum(tp, expr)
                .map(|datum| E::Value(ValueExpr { datum })),
        }
    };
    Some((coerce(low)?, coerce(high)?))
}

fn between_bound_kind_matches(
    expr: &ExprNode,
    info: Option<&sealdb_meta::model::table::TableInfo>,
    kind: Option<sealdb_statistics::HistValueKind>,
    is_bit_literal: impl Fn(&ExprNode) -> bool,
) -> bool {
    let bound_kind = between_operand_kind(expr, info);
    bound_kind == kind
        || (kind == Some(sealdb_statistics::HistValueKind::Number) && is_bit_literal(expr))
}

fn between_operand_kind(
    expr: &ExprNode,
    info: Option<&sealdb_meta::model::table::TableInfo>,
) -> Option<sealdb_statistics::HistValueKind> {
    use sealdb_parser::ast::expressions::ExprNode as E;
    use sealdb_statistics::HistValueKind;
    let expr = expr.unwrap_utf8mb4_literal();
    match expr {
        E::Value(v) => match &v.datum {
            Datum::I64(_) | Datum::U64(_) | Datum::F64(_) | Datum::Decimal(_) => {
                Some(HistValueKind::Number)
            }
            Datum::Bytes(_) | Datum::Bit(_) | Datum::Enum(_) => Some(HistValueKind::Text),
            Datum::Time(_) | Datum::Year(_) => Some(HistValueKind::Time),
            _ => None,
        },
        E::Column(c) => {
            let info = info?;
            let column = info
                .columns
                .iter()
                .find(|col| col.name.o().eq_ignore_ascii_case(&c.name))?;
            Some(sealdb_statistics::kind_of(&column.field_type))
        }
        // `-9223372036854775808` parses as unary minus on a positive literal.
        E::Unary(u) if u.op == Op::UnaryMinus => between_operand_kind(&u.expr, info),
        _ => None,
    }
}

/// True when `expr` reads a binary-charset column (TiDB keeps regexp on root).
fn expr_references_binary_charset(expr: &ExprNode, table: &str) -> bool {
    expr.referenced_columns().iter().any(|(qualifier, name)| {
        let qualifier = qualifier.as_deref().unwrap_or(table);
        crate::core::planbuilder::explain_column_type(qualifier, name)
            .is_some_and(|ft| ft.charset.eq_ignore_ascii_case("binary"))
    })
}

/// Does `expr` read an `ENUM` / `SET` column of `table`?
fn expr_references_enum_column(expr: &ExprNode, table: &str) -> bool {
    expr.referenced_columns().iter().any(|(qualifier, name)| {
        let qualifier = qualifier.as_deref().unwrap_or(table);
        crate::core::planbuilder::explain_column_type(qualifier, name).is_some_and(|ft| {
            matches!(
                ft.tp,
                sealdb_types::field_type::TYPE_ENUM | sealdb_types::field_type::TYPE_SET
            )
        })
    })
}

/// Key columns a point get pins: the index key parts (an expression part is
/// keyed by its canonical text), or the handle column of a handle lookup.
fn point_get_key_columns(
    is: Option<&InfoSchema>,
    current_db: &str,
    table: &str,
    index: Option<&str>,
    handle_column: Option<&str>,
) -> Vec<String> {
    match index {
        Some(name) => statement_table_info(is, current_db, table)
            .and_then(|info| {
                let idx = info
                    .indices
                    .iter()
                    .find(|idx| idx.name.o().eq_ignore_ascii_case(name))?;
                Some(super::expr_index::part_keys(info, idx))
            })
            .unwrap_or_default(),
        None => handle_column
            .map(|c| vec![c.to_string()])
            .unwrap_or_default(),
    }
}

/// Is the conjunct an equality on one of the key columns?
fn is_point_get_key(expr: &ExprNode, key_columns: &[String]) -> bool {
    expr.eq_key_const()
        .is_some_and(|(key, _)| key_columns.iter().any(|c| c.eq_ignore_ascii_case(&key)))
}

/// Reduce a DNF whose key equalities the point get answers:
/// `a = 100 AND (b = 100 OR b = 200)` keeps `or(b = 100, b = 200)`.
///
/// `None` when the conjunct is not a DNF over key equalities; `Some(None)` when
/// every arm is fully answered by the lookup (the filter is redundant).
fn reduce_pinned_dnf(expr: &ExprNode, key_columns: &[String]) -> Option<Option<ExprNode>> {
    let arms = expr.split_dnf();
    if arms.len() < 2
        || !arms.iter().all(|arm| {
            arm.split_cnf_all()
                .iter()
                .any(|c| is_point_get_key(c, key_columns))
        })
    {
        return None;
    }
    let mut leftovers: Vec<ExprNode> = Vec::with_capacity(arms.len());
    for arm in &arms {
        let kept: Vec<ExprNode> = arm
            .split_cnf_all()
            .into_iter()
            .filter(|conjunct| !is_point_get_key(conjunct, key_columns))
            .collect();
        match ExprNode::compose_cnf(kept) {
            // The point get already answers this arm.
            None => return Some(None),
            Some(filter) => leftovers.push(filter),
        }
    }
    Some(leftovers.into_iter().rev().reduce(|right, left| {
        ExprNode::Binary(BinaryOpExpr {
            op: Op::LogicOr,
            left: Box::new(left),
            right: Box::new(right),
            single_cnf_item: false,
        })
    }))
}

/// Infoschema memory tables answer an equality on a string column
/// (`table_name = 'T1'` → `table_name:["t1"]`); values compare under the
/// case-insensitive column collation, so they render lower-cased.
/// Infoschema tables whose `LIKE` / `RLIKE` predicates TiDB folds into the
/// memory table as `<col>_pattern:[…]` scan ranges.
const MEM_TABLE_PATTERN_TABLES: &[&str] = &[
    "tables",
    "columns",
    "statistics",
    "partitions",
    "schemata",
    "sequences",
    "key_column_usage",
    "referential_constraints",
    "tidb_index_usage",
];

/// Peel `col LIKE 'pat'` / `col RLIKE 'pat'` conjuncts off the pushed filter.
/// Returns the remaining conjuncts and the `(column, pattern, is_regexp)` list
/// in TiDB's alphabetical order.
fn split_mem_table_patterns(
    table: &str,
    conjuncts: Vec<ExprNode>,
) -> (Vec<ExprNode>, Vec<(String, String, bool)>) {
    let lower = table.to_ascii_lowercase();
    if !MEM_TABLE_PATTERN_TABLES.contains(&lower.as_str()) {
        return (conjuncts, Vec::new());
    }
    let columns = sealdb_infoschema::tables::virtual_columns(table);
    let mut residual = Vec::new();
    let mut patterns: Vec<(String, String, bool)> = Vec::new();
    for conjunct in conjuncts {
        match mem_table_pattern(&conjunct, &columns) {
            Some(pattern) => patterns.push(pattern),
            None => residual.push(conjunct),
        }
    }
    patterns.sort();
    patterns.dedup_by(|a, b| a == b);
    (residual, patterns)
}

/// Recognize a constant `LIKE` / `RLIKE` pattern on an infoschema column.
fn mem_table_pattern(expr: &ExprNode, columns: &[String]) -> Option<(String, String, bool)> {
    let (column, pattern, is_regexp) = match expr {
        ExprNode::Like(like) if !like.not => {
            let ExprNode::Column(col) = like.expr.as_ref() else {
                return None;
            };
            let datum = like.pattern.const_datum()?;
            (col.name.clone(), datum, false)
        }
        ExprNode::Func(func)
            if func.name.eq_ignore_ascii_case("regexp")
                || func.name.eq_ignore_ascii_case("regexp_like")
                || func.name.eq_ignore_ascii_case("rlike") =>
        {
            if func.args.len() < 2 {
                return None;
            }
            let ExprNode::Column(col) = &func.args[0] else {
                return None;
            };
            (col.name.clone(), func.args[1].const_datum()?, true)
        }
        _ => return None,
    };
    if !columns.iter().any(|c| c.eq_ignore_ascii_case(&column)) {
        return None;
    }
    let pattern = match pattern {
        Datum::Bytes(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        _ => return None,
    };
    Some((column.to_ascii_lowercase(), pattern, is_regexp))
}

fn mem_table_pattern_parts(patterns: &[(String, String, bool)]) -> Vec<String> {
    let mut sorted: Vec<&(String, String, bool)> = patterns.iter().collect();
    sorted.sort();
    sorted
        .into_iter()
        .map(|(column, pattern, _)| format!("{column}_pattern:[{pattern}]"))
        .collect()
}

fn mem_table_range(expr: &ExprNode) -> Option<(String, Vec<String>)> {
    // An IN list is a union of point ranges on one column
    // (`digest IN ('a','b')` → `digests: ["a","b"]`).
    if let ExprNode::InList(list) = expr {
        if list.not {
            return None;
        }
        let ExprNode::Column(col) = list.expr.as_ref() else {
            return None;
        };
        let values = list
            .list
            .iter()
            .map(|item| item.const_datum().and_then(mem_table_value))
            .collect::<Option<Vec<_>>>()?;
        return Some((col.name.to_ascii_lowercase(), values));
    }
    let (column, value) = expr.eq_column_const()?;
    Some((column.to_ascii_lowercase(), vec![mem_table_value(value)?]))
}

fn mem_table_value(value: Datum) -> Option<String> {
    let text = match value {
        Datum::Bytes(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Datum::I64(v) => v.to_string(),
        Datum::U64(v) => v.to_string(),
        _ => return None,
    };
    Some(text.to_lowercase())
}

/// Infoschema string columns carry a case-insensitive collation
/// (`utf8mb4_general_ci`), but the residual `LIKE` stays above the
/// `MemTableScan`. Mark those predicates so evaluation matches TiDB
/// (`column_name LIKE 'I%'` finds `id`).
fn mark_mem_table_like_ci(mut expr: ExprNode, columns: &[String]) -> ExprNode {
    match &mut expr {
        ExprNode::Like(like) => {
            if let ExprNode::Column(col) = like.expr.as_ref()
                && columns.iter().any(|c| c.eq_ignore_ascii_case(&col.name))
            {
                like.ci = true;
            }
        }
        ExprNode::Binary(bin) if matches!(bin.op, Op::LogicAnd | Op::LogicOr | Op::LogicXor) => {
            *bin.left = mark_mem_table_like_ci((*bin.left).clone(), columns);
            *bin.right = mark_mem_table_like_ci((*bin.right).clone(), columns);
        }
        ExprNode::Unary(unary) if matches!(unary.op, Op::Not) => {
            *unary.expr = mark_mem_table_like_ci((*unary.expr).clone(), columns);
        }
        _ => {}
    }
    expr
}

/// Overlay new `col:[…]` fragments onto an existing MemTableScan pushed string,
/// replacing any prior entry for the same column (multi-step push-down).
/// Leaves `PromQL:…` prefixes intact — those contain commas that are not part
/// boundaries.
fn merge_memtable_pushed_parts(existing: &str, new_parts: &[String]) -> String {
    if new_parts.is_empty() {
        return existing.to_string();
    }
    // Metrics PromQL text is opaque; only append extractor suffixes.
    if existing.starts_with("PromQL:") || existing.is_empty() {
        let mut text = existing.to_string();
        for part in new_parts {
            if !text.is_empty() {
                text.push_str(", ");
            }
            text.push_str(part);
        }
        return text;
    }
    // Split only on `, col:` style boundaries (column fragments), preserving order.
    let mut entries: Vec<(String, String)> = Vec::new();
    for part in existing.split(", ").filter(|p| !p.is_empty()) {
        let key = part
            .split_once(':')
            .map(|(c, _)| c.to_string())
            .unwrap_or_else(|| part.to_string());
        if let Some(slot) = entries.iter_mut().find(|(k, _)| k == &key) {
            slot.1 = part.to_string();
        } else {
            entries.push((key, part.to_string()));
        }
    }
    for part in new_parts {
        let key = part
            .split_once(':')
            .map(|(c, _)| c.to_string())
            .unwrap_or_else(|| part.clone());
        if let Some(slot) = entries.iter_mut().find(|(k, _)| k == &key) {
            slot.1 = part.clone();
        } else {
            entries.push((key, part.clone()));
        }
    }
    entries
        .into_iter()
        .map(|(_, v)| v)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Base table a single-scan plan reads, looking through the wrappers a CTE seed
/// can carry (`Projection`, `Selection`, `Limit`, `Sort`).
/// Whether a seed's projection (if any) only passes through plain columns.
/// A computed output (`SELECT NULL`) must not be shadowed by a same-named
/// base table column when pushing a consumer predicate into the seed.
fn seed_is_direct_scan_columns(plan: &PhysicalPlan) -> bool {
    match plan {
        PhysicalPlan::Projection { exprs, child, .. } => {
            exprs.iter().all(|expr| {
                !expr.is_empty()
                    && expr
                        .chars()
                        .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '.' | '$'))
            }) && seed_is_direct_scan_columns(child)
        }
        PhysicalPlan::Selection { child, .. }
        | PhysicalPlan::Sort { child, .. }
        | PhysicalPlan::Limit { child, .. }
        | PhysicalPlan::Distinct { child, .. }
        | PhysicalPlan::UnionScan { child, .. } => seed_is_direct_scan_columns(child),
        PhysicalPlan::TableReader { .. }
        | PhysicalPlan::IndexReader { .. }
        | PhysicalPlan::IndexLookUpReader { .. } => true,
        _ => false,
    }
}

fn seed_scan_table(plan: &PhysicalPlan) -> Option<String> {
    match plan {
        PhysicalPlan::TableReader { table, .. }
        | PhysicalPlan::IndexReader { table, .. }
        | PhysicalPlan::IndexLookUpReader { table, .. } => Some(table.clone()),
        PhysicalPlan::Projection { child, .. }
        | PhysicalPlan::Selection { child, .. }
        | PhysicalPlan::Sort { child, .. }
        | PhysicalPlan::Limit { child, .. }
        | PhysicalPlan::Distinct { child, .. }
        | PhysicalPlan::UnionScan { child, .. } => seed_scan_table(child),
        _ => None,
    }
}

/// Pushed cop filters of every reader in `plan`, as normalised expression text.
fn collect_pushed_filters(plan: &PhysicalPlan, out: &mut Vec<String>) {
    if let PhysicalPlan::TableReader {
        pushed: Some(filter),
        ..
    }
    | PhysicalPlan::IndexReader {
        pushed: Some(filter),
        ..
    }
    | PhysicalPlan::IndexLookUpReader {
        pushed: Some(filter),
        ..
    } = plan
    {
        for conjunct in filter.split_cnf() {
            out.push(conjunct.restore_string().to_ascii_lowercase());
        }
    }
    match plan {
        PhysicalPlan::Projection { child, .. }
        | PhysicalPlan::Selection { child, .. }
        | PhysicalPlan::Sort { child, .. }
        | PhysicalPlan::Limit { child, .. }
        | PhysicalPlan::Distinct { child, .. }
        | PhysicalPlan::UnionScan { child, .. }
        | PhysicalPlan::CTE { seed: child, .. } => collect_pushed_filters(child, out),
        _ => {}
    }
}

/// Does every column of `predicate` address `table` and name a seed output?
fn references_only_seed_columns(predicate: &ExprNode, table: &str, columns: &[String]) -> bool {
    predicate
        .referenced_columns()
        .iter()
        .all(|(qualifier, name)| {
            qualifier
                .as_deref()
                .is_some_and(|qualifier| qualifier.eq_ignore_ascii_case(table))
                && columns.iter().any(|have| have.eq_ignore_ascii_case(name))
        })
}

fn wrap_residual(plan: PhysicalPlan, residual: Vec<ExprNode>) -> PhysicalPlan {
    let Some(filter) = ExprNode::compose_cnf(residual.clone()) else {
        return plan;
    };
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
        // A conjunct the expression blacklist kept out of the coprocessor never
        // had a range derived for it, so TiDB sizes the `Selection` with the
        // plain 0.8 `selectionFactor` instead of the pseudo range selectivity.
        // The same holds for a function the coprocessor cannot evaluate
        // (`greatest`, `truncate`, …): it is filtered only on the TiDB side.
        let read_table = crate::core::explain::first_read_table(&plan).unwrap_or_default();
        let est_rows = residual
            .iter()
            .any(|expr| {
                super::blacklist::expr_contains_blacklisted_pushdown(expr)
                    || (super::blacklist::expr_pushdown_disabled("enum")
                        && expr_references_enum_column(expr, read_table))
                    || !cop_pushable(expr, read_table)
            })
            .then(|| super::explain::est_rows(&plan) * 0.8);
        PhysicalPlan::Selection {
            explain_meta: ExplainMeta {
                selection_est: est_rows,
                ..Default::default()
            },
            child: Box::new(plan),
            filter,
        }
    }
}

/// Evaluate a residual filter with the point-get key values substituted:
/// `b + 1 = 3` under `b = 2` is constantly true, so TiDB drops it.
/// `None` when the expression cannot be folded (unknown column shape, error).
fn fold_with_pinned(
    expr: &ExprNode,
    table: &str,
    pinned: &[(String, Datum)],
) -> Option<sealdb_types::Datum> {
    let substituted = substitute_pinned_columns(expr, table, pinned)?;
    sealdb_expression::eval_expr(&substituted).ok()
}

fn substitute_pinned_columns(
    expr: &ExprNode,
    table: &str,
    pinned: &[(String, Datum)],
) -> Option<ExprNode> {
    use sealdb_parser::ast::expressions::{
        BinaryOpExpr, ExprNode, FuncCastExpr, UnaryOpExpr, ValueExpr,
    };
    match expr {
        ExprNode::Column(c) => {
            let same_table = c
                .table
                .as_deref()
                .is_none_or(|t| t.is_empty() || t.eq_ignore_ascii_case(table));
            if !same_table {
                return None;
            }
            pinned
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(&c.name))
                .map(|(_, value)| {
                    ExprNode::Value(ValueExpr {
                        datum: value.clone(),
                    })
                })
        }
        ExprNode::Value(_) => Some(expr.clone()),
        ExprNode::Binary(bin) => Some(ExprNode::Binary(BinaryOpExpr {
            op: bin.op,
            left: Box::new(substitute_pinned_columns(&bin.left, table, pinned)?),
            right: Box::new(substitute_pinned_columns(&bin.right, table, pinned)?),
            single_cnf_item: bin.single_cnf_item,
        })),
        ExprNode::Unary(unary) => Some(ExprNode::Unary(UnaryOpExpr {
            op: unary.op,
            expr: Box::new(substitute_pinned_columns(&unary.expr, table, pinned)?),
        })),
        ExprNode::Cast(cast) => Some(ExprNode::Cast(FuncCastExpr {
            expr: Box::new(substitute_pinned_columns(&cast.expr, table, pinned)?),
            target: cast.target.clone(),
            json: cast.json,
        })),
        _ => None,
    }
}

/// TiDB `PredicateSimplification` (`updateOrPredicate`) on one pushed filter:
/// a scalar conjunct (`b = 300`) rules out the OR arms it contradicts
/// (`a = 100 AND b = 100`), so `(a = 100 AND b = 100) OR a = 200` collapses to
/// `a = 200`. A single surviving arm spreads into the CNF list the way TiDB
/// prints the cop Selection.
fn simplify_or_arms(
    filter: ExprNode,
    table_info: Option<&sealdb_meta::model::table::TableInfo>,
) -> ExprNode {
    let conjuncts = filter.split_cnf_all();
    let top_pins: Vec<(String, Datum)> = conjuncts
        .iter()
        .filter_map(|cond| cond.eq_key_const())
        .map(|(col, value)| (col.to_ascii_lowercase(), value))
        .collect();
    let pin_names: Vec<String> = top_pins.iter().map(|(name, _)| name.clone()).collect();
    let mut out: Vec<ExprNode> = Vec::new();
    let mut changed = false;
    for cond in conjuncts {
        if !matches!(&cond, ExprNode::Binary(bin) if bin.op == Op::LogicOr) {
            out.push(cond);
            continue;
        }
        // TiDB `ColumnSubstitute` abandons the whole CNF item when a constant
        // cannot be propagated into `length(col)` (PAD SPACE collation), so
        // `a = 'x' AND (length(a) = 5 OR a < 'y')` keeps its OR arms.
        if super::rule_constant_fold::length_pad_space_guard(table_info, &pin_names, &cond) {
            out.push(cond);
            continue;
        }
        let mut kept: Vec<Vec<ExprNode>> = Vec::new();
        let mut dropped_arm = false;
        for arm in cond.split_dnf() {
            let arm_conjuncts = arm.split_cnf_all();
            let mut pins = top_pins.clone();
            for (col, value) in arm_conjuncts.iter().filter_map(|cc| cc.eq_key_const()) {
                let col = col.to_ascii_lowercase();
                if !pins.iter().any(|(name, _)| *name == col) {
                    pins.push((col, value));
                }
            }
            let mut alive = true;
            let mut remaining: Vec<ExprNode> = Vec::new();
            for conjunct in arm_conjuncts {
                let own = conjunct
                    .eq_key_const()
                    .map(|(col, _)| col.to_ascii_lowercase())
                    .into_iter()
                    .collect::<Vec<_>>();
                let relevant: Vec<(String, Datum)> = pins
                    .iter()
                    .filter(|(col, _)| !own.iter().any(|own| own == col))
                    .cloned()
                    .collect();
                let rewritten = if relevant.is_empty() {
                    conjunct
                } else {
                    super::planbuilder::substitute_eq_columns(&conjunct, &relevant)
                        .unwrap_or(conjunct)
                };
                match constant_truth(&rewritten) {
                    // Only a pin makes an arm contradictory. A literal arm
                    // (`or(0, eq(a, -1))` from partition pruning) stays as
                    // TiDB prints it.
                    Some(false) if !relevant.is_empty() => {
                        alive = false;
                        break;
                    }
                    Some(false) | Some(true) if relevant.is_empty() => return filter,
                    Some(false) => {
                        alive = false;
                        break;
                    }
                    Some(true) => {
                        changed = true;
                    }
                    None => remaining.push(rewritten),
                }
            }
            if alive {
                kept.push(remaining);
            } else {
                dropped_arm = true;
            }
        }
        if !dropped_arm {
            out.push(cond);
            continue;
        }
        changed = true;
        match kept.len() {
            0 => return filter,
            1 => out.extend(kept.pop().unwrap_or_default()),
            _ => {
                let arms: Vec<ExprNode> = kept
                    .into_iter()
                    .filter_map(ExprNode::compose_cnf)
                    .map(|arm| arm.rewrite_row_in_dnf())
                    .collect();
                if let Some(arm) = arms.into_iter().reduce(|left, right| {
                    ExprNode::Binary(sealdb_parser::ast::expressions::BinaryOpExpr {
                        op: Op::LogicOr,
                        left: Box::new(left),
                        right: Box::new(right),
                        single_cnf_item: false,
                    })
                }) {
                    out.push(arm);
                }
            }
        }
    }
    if !changed {
        return filter;
    }
    ExprNode::compose_cnf(out).unwrap_or(filter)
}

/// Truth value of a column-free predicate, `None` when it still reads columns.
fn constant_truth(expr: &ExprNode) -> Option<bool> {
    if !expr.referenced_columns().is_empty() {
        return None;
    }
    let value = sealdb_expression::eval_expr(expr).ok()?;
    if value.is_null() {
        return Some(false);
    }
    Some(value.as_i64().map(|v| v != 0).unwrap_or(true))
}

fn and_opt(left: Option<ExprNode>, right: Option<ExprNode>) -> Option<ExprNode> {
    match (left, right) {
        (None, other) | (other, None) => other,
        (Some(left), Some(right)) => {
            // A conjunct can reach the same scan twice (e.g. a WHERE predicate
            // mirrored through a join key that the child already received).
            // TiDB keeps a single copy, so drop the duplicates by their
            // rendered text.
            let existing: Vec<String> = right
                .split_cnf()
                .iter()
                .map(|c| super::explain::explain_pushed_filter("t", c))
                .collect();
            let kept: Vec<ExprNode> = left
                .split_cnf()
                .into_iter()
                .filter(|c| !existing.contains(&super::explain::explain_pushed_filter("t", c)))
                .collect();
            match ExprNode::compose_cnf(kept) {
                Some(kept) => ExprNode::compose_cnf(vec![kept, right]),
                None => Some(right),
            }
        }
    }
}

/// Integer type bounds `(min, max)` for the column's field type.
pub(crate) fn int_bounds(ft: &sealdb_types::field_type::FieldType) -> Option<(i128, i128)> {
    use sealdb_types::field_type::*;
    let (lo, hi) = if ft.is_unsigned() {
        match ft.tp {
            TYPE_TINY => (0, u8::MAX as i128),
            TYPE_SHORT => (0, u16::MAX as i128),
            TYPE_INT24 => (0, (1i128 << 24) - 1),
            TYPE_LONG => (0, u32::MAX as i128),
            TYPE_LONG_LONG => (0, u64::MAX as i128),
            _ => return None,
        }
    } else {
        match ft.tp {
            TYPE_TINY => (i8::MIN as i128, i8::MAX as i128),
            TYPE_SHORT => (i16::MIN as i128, i16::MAX as i128),
            TYPE_INT24 => (-(1i128 << 23), (1i128 << 23) - 1),
            TYPE_LONG => (i32::MIN as i128, i32::MAX as i128),
            TYPE_LONG_LONG => (i64::MIN as i128, i64::MAX as i128),
            _ => return None,
        }
    };
    Some((lo, hi))
}

/// True when the conjunct is a range bound that always holds inside the
/// column's NOT NULL type domain (`col >= T::MIN`, `col <= T::MAX`, …).
fn full_domain_conjunct(info: &sealdb_meta::TableInfo, expr: &ExprNode) -> bool {
    use sealdb_parser::opcode::Op;
    let ExprNode::Binary(bin) = expr else {
        return false;
    };
    let (col, value, flipped) = match (bin.left.as_ref(), bin.right.as_ref()) {
        (ExprNode::Column(c), other) => (c, const_i128(other), false),
        (other, ExprNode::Column(c)) => (c, const_i128(other), true),
        _ => return false,
    };
    let Some(value) = value else {
        return false;
    };
    // Dropping a bound also drops its NULL filter, so the column must be
    // NOT NULL: the PRIMARY KEY (clustered handle or index).
    let non_null = (info.pk_is_handle
        && info
            .handle_column()
            .is_some_and(|c| c.name.o().eq_ignore_ascii_case(&col.name)))
        || info.indices.iter().any(|idx| {
            idx.primary
                && idx
                    .columns
                    .iter()
                    .any(|c| c.name.o().eq_ignore_ascii_case(&col.name))
        });
    if !non_null {
        return false;
    }
    let Some(column) = info
        .columns
        .iter()
        .find(|c| c.name.o().eq_ignore_ascii_case(&col.name))
    else {
        return false;
    };
    let Some((lo, hi)) = int_bounds(&column.field_type) else {
        return false;
    };
    let op = if flipped {
        match bin.op {
            Op::Lt => Op::Gt,
            Op::Le => Op::Ge,
            Op::Gt => Op::Lt,
            Op::Ge => Op::Le,
            other => other,
        }
    } else {
        bin.op
    };
    match op {
        Op::Ge => value <= lo,
        Op::Le => value >= hi,
        _ => false,
    }
}

pub(crate) fn const_i128(expr: &ExprNode) -> Option<i128> {
    match expr {
        ExprNode::Value(v) => match &v.datum {
            Datum::I64(v) => Some(*v as i128),
            Datum::U64(v) => Some(*v as i128),
            Datum::F64(v) if v.fract() == 0.0 => Some(*v as i128),
            Datum::Decimal(d) => d.to_string().parse().ok(),
            Datum::Bytes(b) => std::str::from_utf8(b).ok()?.trim().parse().ok(),
            _ => None,
        },
        // `-9223372036854775808` parses as unary minus on a positive literal.
        ExprNode::Unary(u) if u.op == sealdb_parser::opcode::Op::UnaryMinus => {
            const_i128(&u.expr).map(|v| -v)
        }
        _ => None,
    }
}

fn is_handle_eq_on(expr: &ExprNode, handle: i64, column: &str) -> bool {
    expr.eq_column_const().is_some_and(|(col, value)| {
        col.eq_ignore_ascii_case(column) && datum_as_i64(&value) == Some(handle)
    })
}

fn is_handle_eq(expr: &ExprNode, handle: i64) -> bool {
    expr.eq_column_const()
        .and_then(|(_, value)| datum_as_i64(&value))
        .is_some_and(|v| v == handle)
}

fn datum_as_i64(value: &Datum) -> Option<i64> {
    match value {
        Datum::I64(v) => Some(*v),
        Datum::U64(v) => Some(*v as i64),
        Datum::F64(v) if v.fract() == 0.0 && *v >= i64::MIN as f64 && *v <= i64::MAX as f64 => {
            Some(*v as i64)
        }
        Datum::Bytes(b) => std::str::from_utf8(b).ok()?.trim().parse().ok(),
        _ => None,
    }
}

fn is_in_list_on(expr: &ExprNode, column: &str) -> bool {
    expr.column_in_consts()
        .is_some_and(|(name, _)| name.eq_ignore_ascii_case(column))
}

/// Row-IN list whose columns are exactly the batch point get key columns.
fn is_row_in_list_on(expr: &ExprNode, tuple_columns: &[String]) -> bool {
    expr.row_in_consts_with_len().is_some_and(|(names, _, _)| {
        names.len() == tuple_columns.len()
            && names.iter().all(|name| {
                tuple_columns
                    .iter()
                    .any(|col| col.eq_ignore_ascii_case(name))
            })
    })
}

/// OR of AND equalities whose arms exactly constrain the batch point get key.
fn is_dnf_point_rows(expr: &ExprNode, tuple_columns: &[String]) -> bool {
    let arms = expr.split_dnf();
    arms.len() > 1
        && arms.iter().all(|arm| {
            let eqs: Vec<(String, Datum)> = arm
                .split_cnf_all()
                .into_iter()
                .filter_map(|item| item.eq_key_const())
                .collect();
            // Every arm conjunct must be one of the key parts (a shard rewrite
            // adds a redundant `tidb_shard(a) = <bucket>` next to `a = 100`),
            // and the arm must pin them all.
            eqs.len() >= tuple_columns.len()
                && eqs.iter().all(|(name, _)| {
                    tuple_columns
                        .iter()
                        .any(|column| column.eq_ignore_ascii_case(name))
                })
                && tuple_columns.iter().all(|column| {
                    eqs.iter()
                        .any(|(name, _)| name.eq_ignore_ascii_case(column))
                })
        })
}

enum Side {
    Left,
    Right,
    /// Predicate on the null-supplying side of an outer join. Only a
    /// null-rejecting predicate may go there, and TiDB then turns the outer
    /// join into an inner one.
    NullSupplying,
    Residual,
}

/// Whether `expr` rejects a row whose side columns are all `NULL` (TiDB
/// `outerJoin` predicate simplification): `t.a > 0` yields `NULL` there, while
/// `t.a IS NULL` yields `TRUE`. Evaluate the predicate with every column
/// replaced by `NULL`; anything that is not a plain `TRUE` rejects the row.
pub(crate) fn null_rejecting(expr: &ExprNode) -> bool {
    if expr.has_subquery() {
        return false;
    }
    fn nullify(expr: &ExprNode) -> ExprNode {
        match expr {
            ExprNode::Column(_) => {
                ExprNode::Value(sealdb_parser::ast::expressions::ValueExpr { datum: Datum::Null })
            }
            ExprNode::Binary(bin) => {
                ExprNode::Binary(sealdb_parser::ast::expressions::BinaryOpExpr {
                    op: bin.op,
                    left: Box::new(nullify(&bin.left)),
                    right: Box::new(nullify(&bin.right)),
                    single_cnf_item: bin.single_cnf_item,
                })
            }
            ExprNode::Unary(un) => ExprNode::Unary(sealdb_parser::ast::expressions::UnaryOpExpr {
                op: un.op,
                expr: Box::new(nullify(&un.expr)),
            }),
            ExprNode::Func(f) => {
                let mut f = f.clone();
                f.args = f.args.iter().map(nullify).collect();
                ExprNode::Func(f)
            }
            ExprNode::Cast(c) => {
                let mut c = c.clone();
                c.expr = Box::new(nullify(&c.expr));
                ExprNode::Cast(c)
            }
            ExprNode::IsNull(n) => {
                let mut n = n.clone();
                n.expr = Box::new(nullify(&n.expr));
                ExprNode::IsNull(n)
            }
            ExprNode::InList(list) => {
                let mut list = list.clone();
                list.expr = Box::new(nullify(&list.expr));
                list.list = list.list.iter().map(nullify).collect();
                ExprNode::InList(list)
            }
            _ => expr.clone(),
        }
    }
    match sealdb_expression::eval_expr(&nullify(expr)) {
        Ok(datum) => !matches!(datum, Datum::I64(1) | Datum::U64(1) | Datum::Bool(true)),
        // Unevaluable predicates stay where they are (residual), which never
        // changes the result set.
        Err(_) => false,
    }
}

/// Classify a predicate over a whole join subtree: the side owns `expr` when every
/// column qualifier names one of the subtree's tables. A chained join labels
/// only its outermost sides, so a filter on the preserved base table has to be
/// matched against the base table nested inside.
fn classify_subtree(
    expr: &ExprNode,
    left_tables: &std::collections::HashSet<String>,
    right_tables: &std::collections::HashSet<String>,
    left_cols: &[String],
    right_cols: &[String],
    tp: JoinType,
) -> Side {
    if expr.has_subquery() {
        return Side::Residual;
    }
    let cols = expr.referenced_columns();
    if cols.is_empty() {
        return Side::Residual;
    }
    let owns = |table: Option<&str>,
                name: &str,
                tables: &std::collections::HashSet<String>,
                names: &[String]| {
        if let Some(table) = table {
            return tables.contains(&table.to_ascii_lowercase());
        }
        names.iter().any(|col| col.eq_ignore_ascii_case(name))
    };
    let mut left = true;
    let mut right = true;
    for (table, name) in cols {
        // An unqualified name that both sides own is ambiguous: keep it above
        // the join rather than guessing.
        let on_left = owns(table.as_deref(), &name, left_tables, left_cols);
        let on_right = owns(table.as_deref(), &name, right_tables, right_cols);
        if on_left && on_right {
            return Side::Residual;
        }
        if !on_left {
            left = false;
        }
        if !on_right {
            right = false;
        }
        if !on_left && !on_right {
            return Side::Residual;
        }
    }
    match (left, right, tp) {
        (true, false, JoinType::RightOuter) => Side::NullSupplying,
        (true, false, _) => Side::Left,
        (false, true, JoinType::Inner | JoinType::Cross | JoinType::Semi | JoinType::Anti) => {
            Side::Right
        }
        (false, true, JoinType::RightOuter) => Side::Right,
        (false, true, JoinType::LeftOuter) => Side::NullSupplying,
        (true, true, _) => Side::Residual,
        (false, false, _) => Side::Residual,
    }
}

fn table_columns(
    is: Option<&InfoSchema>,
    current_db: &str,
    table: &str,
    aliases: &QueryAliases,
) -> Vec<String> {
    let Some(is) = is else {
        return Vec::new();
    };
    let table = aliased_table(table, aliases);
    statement_table_info(Some(is), current_db, table)
        .or_else(|| {
            is.all_schemas()
                .into_iter()
                .find_map(|db| is.table_by_name(db.name.o(), table))
        })
        .map(|info| {
            info.columns
                .iter()
                .map(|col| col.name.o().to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// Column names of every table in a subtree (unqualified-column matching).
fn table_columns_of(
    is: Option<&InfoSchema>,
    current_db: &str,
    tables: &std::collections::HashSet<String>,
    aliases: &QueryAliases,
) -> Vec<String> {
    let mut out = Vec::new();
    for table in tables {
        for column in table_columns(is, current_db, table, aliases) {
            if !out
                .iter()
                .any(|known: &String| known.eq_ignore_ascii_case(&column))
            {
                out.push(column);
            }
        }
    }
    out
}

/// Lower-cased table names owned by a join subtree (HashJoin/MergeJoin carry
/// both sides' table names at every level).
fn collect_join_tables(plan: &PhysicalPlan, out: &mut std::collections::HashSet<String>) {
    match plan {
        PhysicalPlan::HashJoin {
            left,
            right,
            left_table,
            right_table,
            ..
        } => {
            out.insert(left_table.to_ascii_lowercase());
            out.insert(right_table.to_ascii_lowercase());
            collect_join_tables(left, out);
            collect_join_tables(right, out);
        }
        PhysicalPlan::MergeJoin {
            left,
            right,
            left_table,
            right_table,
            ..
        } => {
            out.insert(left_table.to_ascii_lowercase());
            out.insert(right_table.to_ascii_lowercase());
            collect_join_tables(left, out);
            collect_join_tables(right, out);
        }
        _ => {}
    }
}

/// A side that holds no nested join is a single base table (or a leaf such as
/// a CTE/derived table): every column of its ON operand belongs to it.
fn is_single_table_subtree(plan: &PhysicalPlan) -> bool {
    match plan {
        PhysicalPlan::HashJoin { .. } | PhysicalPlan::MergeJoin { .. } => false,
        PhysicalPlan::Projection { child, .. } | PhysicalPlan::Distinct { child, .. } => {
            is_single_table_subtree(child)
        }
        _ => true,
    }
}

fn is_true_expr(expr: &ExprNode) -> bool {
    matches!(expr, ExprNode::Value(value) if value.datum == Datum::I64(1))
}

/// Column name → owning tables for every table joined in a subtree.
fn column_owners(
    tables: &std::collections::HashSet<String>,
    is: Option<&InfoSchema>,
    current_db: &str,
    aliases: &QueryAliases,
) -> std::collections::HashMap<String, Vec<String>> {
    let mut map: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    for table in tables {
        for col in table_columns(is, current_db, table, aliases) {
            map.entry(col.to_ascii_lowercase())
                .or_default()
                .push(table.clone());
        }
    }
    map
}

/// Which table a (possibly qualified) column reference resolves to inside one
/// join side. A qualifier is only honoured for a table that this side really
/// owns: `eq(t1.id, t2.id)` must not look like "owned by the left side" just
/// because `t1` is written down, otherwise a cross-table equality can never
/// become the join key.
fn owner_of(
    table: Option<&str>,
    col: &str,
    map: &std::collections::HashMap<String, Vec<String>>,
    tables: &std::collections::HashSet<String>,
) -> Option<String> {
    if let Some(table) = table {
        let table = table.to_ascii_lowercase();
        if !tables.contains(&table) {
            return None;
        }
        // A known column must be listed under this table; an unresolved
        // subtree (alias not in the infoschema) leaves `map` empty and relies
        // on the qualifier alone.
        return match map.get(&col.to_ascii_lowercase()) {
            Some(owners) => owners.contains(&table).then_some(table),
            None => Some(table),
        };
    }
    let owners = map.get(&col.to_ascii_lowercase())?;
    (owners.len() == 1).then(|| owners[0].clone())
}

/// The single join input that owns every column of `expr`, or `None` when the
/// expression is constant, spans inputs, or names an unknown table.
fn expr_owned_by_side(
    expr: &ExprNode,
    map: &std::collections::HashMap<String, Vec<String>>,
    tables: &std::collections::HashSet<String>,
) -> Option<String> {
    let mut owner: Option<String> = None;
    for (table, name) in expr.referenced_columns() {
        let table = table?;
        let current = owner_of(Some(&table), &name, map, tables)?;
        if owner.as_ref().is_some_and(|seen| seen != &current) {
            return None;
        }
        owner = Some(current);
    }
    owner
}

/// Which join side owns every column of `expr`; `None` when a column belongs
/// to both sides / is unknown (so the conjunct stays residual or becomes a key).
/// A cross-table equality can only replace the join filter when both columns
/// have the same declared type. Unknown columns (aliases, derived sides) keep
/// the historical behaviour and are promoted.
fn same_join_key_type(
    key: &ExprNode,
    is: Option<&InfoSchema>,
    current_db: &str,
    aliases: &QueryAliases,
) -> bool {
    use sealdb_parser::opcode::Op;
    let ExprNode::Binary(bin) = key else {
        return true;
    };
    if bin.op != Op::Eq {
        return true;
    }
    let (ExprNode::Column(lhs), ExprNode::Column(rhs)) = (bin.left.as_ref(), bin.right.as_ref())
    else {
        return true;
    };
    let tp = |col: &sealdb_parser::ast::expressions::ColumnNameExpr| -> Option<u8> {
        let table = col.table.as_deref()?;
        let (db, table) = match table.split_once('.') {
            Some((db, table)) => (db.to_string(), table.to_string()),
            None => (current_db.to_string(), table.to_string()),
        };
        let table = aliased_table(&table, aliases).to_string();
        let info = is?.table_by_name(&db, &table)?;
        info.columns
            .iter()
            .find(|c| c.name.o().eq_ignore_ascii_case(&col.name))
            .map(|c| c.field_type.tp)
    };
    // The string family (CHAR / VARCHAR / VAR_STRING) compares through the
    // same collation-aware path, so its members are interchangeable as hash
    // keys even though the stored type codes differ. Integer widths likewise
    // share canonical numeric hashing in the executor (`int = bigint` is a
    // normal hash key in TiDB).
    let family = |tp: u8| match tp {
        sealdb_types::TYPE_STRING | sealdb_types::TYPE_VAR_STRING | sealdb_types::TYPE_VARCHAR => {
            sealdb_types::TYPE_VAR_STRING
        }
        sealdb_types::TYPE_TINY
        | sealdb_types::TYPE_SHORT
        | sealdb_types::TYPE_INT24
        | sealdb_types::TYPE_LONG
        | sealdb_types::TYPE_LONG_LONG
        | sealdb_types::TYPE_YEAR => sealdb_types::TYPE_LONG_LONG,
        other => other,
    };
    match (tp(lhs), tp(rhs)) {
        (Some(a), Some(b)) => family(a) == family(b),
        _ => true,
    }
}

/// Whether `expr` references columns owned by both join sides (and none that
/// neither side owns). A cross-side predicate over base tables.
fn references_both_join_sides(
    expr: &ExprNode,
    left_map: &std::collections::HashMap<String, Vec<String>>,
    right_map: &std::collections::HashMap<String, Vec<String>>,
    left_tables: &std::collections::HashSet<String>,
    right_tables: &std::collections::HashSet<String>,
) -> bool {
    if expr.has_subquery() {
        return false;
    }
    let cols = expr.referenced_columns();
    if cols.is_empty() {
        return false;
    }
    let mut left = false;
    let mut right = false;
    for (table, name) in cols {
        let on_left = owner_of(table.as_deref(), &name, left_map, left_tables).is_some();
        let on_right = owner_of(table.as_deref(), &name, right_map, right_tables).is_some();
        if on_left && !on_right {
            left = true;
        } else if on_right && !on_left {
            right = true;
        } else if on_left && on_right {
            // Ambiguous unqualified name (self-join): TiDB keeps the predicate
            // above the join instead of guessing a side.
            return false;
        } else {
            return false;
        }
    }
    left && right
}

fn resolve_conjunct_side(
    expr: &ExprNode,
    left_map: &std::collections::HashMap<String, Vec<String>>,
    right_map: &std::collections::HashMap<String, Vec<String>>,
    left_tables: &std::collections::HashSet<String>,
    right_tables: &std::collections::HashSet<String>,
) -> Option<Side> {
    let cols = expr.referenced_columns();
    if cols.is_empty() {
        return None;
    }
    let mut left = true;
    let mut right = true;
    for (table, name) in cols {
        let on_left = owner_of(table.as_deref(), &name, left_map, left_tables).is_some();
        let on_right = owner_of(table.as_deref(), &name, right_map, right_tables).is_some();
        if !on_left {
            left = false;
        }
        if !on_right {
            right = false;
        }
        if !on_left && !on_right {
            return None;
        }
    }
    match (left, right) {
        (true, false) => Some(Side::Left),
        (false, true) => Some(Side::Right),
        _ => None,
    }
}

/// Bind unqualified columns of a join's `ON` to the input that owns them
/// (`ON code = id` → `t1.code = t2.id`). TiDB resolves identifiers during
/// planning; SealDB keeps the written AST, and `equal:[…]` / `other cond:` only
/// classify qualified `Column = Column` keys.
fn qualify_join_on_columns(
    expr: &ExprNode,
    left_map: &std::collections::HashMap<String, Vec<String>>,
    right_map: &std::collections::HashMap<String, Vec<String>>,
    left_tables: &std::collections::HashSet<String>,
    right_tables: &std::collections::HashSet<String>,
) -> Option<ExprNode> {
    use sealdb_parser::ast::expressions::{BinaryOpExpr, ExprNode, FuncCastExpr, UnaryOpExpr};
    match expr {
        ExprNode::Column(c) => {
            if c.table.is_some() {
                return None;
            }
            let left = owner_of(None, &c.name, left_map, left_tables);
            let right = owner_of(None, &c.name, right_map, right_tables);
            let owner = match (left, right) {
                (Some(owner), None) | (None, Some(owner)) => owner,
                _ => return None,
            };
            let mut c = c.clone();
            c.table = Some(owner);
            Some(ExprNode::Column(c))
        }
        ExprNode::Binary(b) => {
            let left =
                qualify_join_on_columns(&b.left, left_map, right_map, left_tables, right_tables);
            let right =
                qualify_join_on_columns(&b.right, left_map, right_map, left_tables, right_tables);
            if left.is_none() && right.is_none() {
                return None;
            }
            Some(ExprNode::Binary(BinaryOpExpr {
                op: b.op,
                left: Box::new(left.unwrap_or_else(|| b.left.as_ref().clone())),
                right: Box::new(right.unwrap_or_else(|| b.right.as_ref().clone())),
                single_cnf_item: b.single_cnf_item,
            }))
        }
        ExprNode::Unary(u) => {
            qualify_join_on_columns(&u.expr, left_map, right_map, left_tables, right_tables).map(
                |inner| {
                    ExprNode::Unary(UnaryOpExpr {
                        op: u.op,
                        expr: Box::new(inner),
                    })
                },
            )
        }
        ExprNode::Cast(c) => {
            qualify_join_on_columns(&c.expr, left_map, right_map, left_tables, right_tables).map(
                |inner| {
                    ExprNode::Cast(FuncCastExpr {
                        expr: Box::new(inner),
                        target: c.target.clone(),
                        json: c.json,
                    })
                },
            )
        }
        ExprNode::IsNull(n) => {
            qualify_join_on_columns(&n.expr, left_map, right_map, left_tables, right_tables).map(
                |inner| {
                    let mut n = n.clone();
                    n.expr = Box::new(inner);
                    ExprNode::IsNull(n)
                },
            )
        }
        ExprNode::Func(f) => {
            let mut changed = false;
            let args: Vec<ExprNode> = f
                .args
                .iter()
                .map(|arg| {
                    match qualify_join_on_columns(
                        arg,
                        left_map,
                        right_map,
                        left_tables,
                        right_tables,
                    ) {
                        Some(new) => {
                            changed = true;
                            new
                        }
                        None => arg.clone(),
                    }
                })
                .collect();
            if !changed {
                return None;
            }
            let mut f = f.clone();
            f.args = args;
            Some(ExprNode::Func(f))
        }
        _ => None,
    }
}

/// True when the expression carries an `IN` list: those mirrors are the ones
/// `derive_equal_cond_preds` does not create, so the join pushdown appends the
/// copy to the other side itself (TiDB `propagateColumnEQ`).
fn mirrored_contains_in_list(expr: &ExprNode) -> bool {
    match expr {
        ExprNode::InList(_) => true,
        ExprNode::Binary(bin) => {
            mirrored_contains_in_list(&bin.left) || mirrored_contains_in_list(&bin.right)
        }
        ExprNode::Unary(u) => mirrored_contains_in_list(&u.expr),
        ExprNode::Cast(c) => mirrored_contains_in_list(&c.expr),
        ExprNode::IsNull(n) => mirrored_contains_in_list(&n.expr),
        ExprNode::Func(f) => f.args.iter().any(mirrored_contains_in_list),
        _ => false,
    }
}

/// TiDB `RefineComparedConstant` for temporal columns: `col < '1976-09-09 …'`
/// compares a `Time` datum, so the literal is folded to the column type before
/// the cop filter renders. Only the constant operand is rewritten.
fn coerce_temporal_comparison(
    pred: &ExprNode,
    info: &sealdb_meta::model::table::TableInfo,
) -> Option<ExprNode> {
    use sealdb_parser::ast::expressions::ValueExpr;
    let ExprNode::Binary(bin) = pred else {
        return None;
    };
    if !matches!(
        bin.op,
        Op::Eq | Op::NullSafeEq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge
    ) {
        return None;
    }
    let coerce = |column: &ExprNode, value: &ExprNode| -> Option<ExprNode> {
        let ExprNode::Column(column) = column else {
            return None;
        };
        let field = info
            .columns
            .iter()
            .find(|field| field.name.o().eq_ignore_ascii_case(&column.name))?;
        let datum = crate::core::planbuilder::temporal_literal(value, &field.field_type)?;
        Some(ExprNode::Value(ValueExpr { datum }))
    };
    let (left, right) = match coerce(&bin.left, &bin.right) {
        Some(right) => (bin.left.as_ref().clone(), right),
        None => {
            let left = coerce(&bin.right, &bin.left)?;
            (left, bin.right.as_ref().clone())
        }
    };
    Some(ExprNode::Binary(BinaryOpExpr {
        op: bin.op,
        left: Box::new(left),
        right: Box::new(right),
        single_cnf_item: bin.single_cnf_item,
    }))
}

/// TiDB `tryToReplaceCond` refuses to substitute a column inside a
/// null-sensitive or non-foldable function (`case`, `if`, `ifnull`, `<=>`,
/// `isnull`, volatile builtins). A subtree that still carries one of those
/// must not be mirrored across an outer-join key.
fn outer_join_mirror_blocked(expr: &ExprNode) -> bool {
    match expr {
        ExprNode::Case(_) | ExprNode::IsNull(_) => true,
        ExprNode::Binary(b) => {
            b.op == Op::NullSafeEq
                || outer_join_mirror_blocked(&b.left)
                || outer_join_mirror_blocked(&b.right)
        }
        ExprNode::Unary(u) => outer_join_mirror_blocked(&u.expr),
        ExprNode::Cast(c) => outer_join_mirror_blocked(&c.expr),
        ExprNode::Func(f) => {
            let name = f.name.to_ascii_lowercase();
            matches!(
                name.as_str(),
                "if" | "ifnull"
                    | "sysdate"
                    | "found_rows"
                    | "rand"
                    | "random_bytes"
                    | "uuid"
                    | "uuid_v4"
                    | "uuid_v7"
                    | "uuid_short"
                    | "sleep"
                    | "row"
                    | "values"
                    | "set_var"
                    | "get_var"
                    | "get_param"
                    | "benchmark"
                    | "dayname"
                    | "nextval"
                    | "lastval"
                    | "setval"
                    | "any_value"
                    | "now"
                    | "current_timestamp"
                    | "utc_time"
                    | "curtime"
                    | "current_time"
                    | "utc_timestamp"
                    | "unix_timestamp"
                    | "curdate"
                    | "current_date"
                    | "utc_date"
            ) || f.args.iter().any(outer_join_mirror_blocked)
        }
        ExprNode::InList(l) => {
            outer_join_mirror_blocked(&l.expr) || l.list.iter().any(outer_join_mirror_blocked)
        }
        ExprNode::Between(b) => {
            outer_join_mirror_blocked(&b.expr)
                || outer_join_mirror_blocked(&b.low)
                || outer_join_mirror_blocked(&b.high)
        }
        ExprNode::Like(l) => {
            outer_join_mirror_blocked(&l.expr) || outer_join_mirror_blocked(&l.pattern)
        }
        ExprNode::Row(r) => r.exprs.iter().any(outer_join_mirror_blocked),
        _ => false,
    }
}

/// Substitute the preserved-side join key column of an outer join with its
/// null-supplying counterpart inside a predicate. Only columns qualified by
/// `from_table` (or unqualified columns with the same name) are rewritten.
fn mirror_outer_join_predicate(
    expr: &ExprNode,
    from_table: &str,
    from_name: &str,
    to_table: &str,
    to_name: &str,
) -> Option<ExprNode> {
    use sealdb_parser::ast::expressions::{
        BetweenExpr, CaseExpr, FuncCastExpr, InListExpr, IsNullExpr, PatternLikeExpr, RowExpr,
        UnaryOpExpr,
    };
    if outer_join_mirror_blocked(expr) {
        return None;
    }
    fn walk(
        expr: &ExprNode,
        from_table: &str,
        from_name: &str,
        to_table: &str,
        to_name: &str,
    ) -> (ExprNode, bool) {
        match expr {
            ExprNode::Column(c) => {
                let same_table = c
                    .table
                    .as_deref()
                    .is_some_and(|t| t.eq_ignore_ascii_case(from_table));
                let unqualified = c.table.is_none();
                if c.name.eq_ignore_ascii_case(from_name) && (same_table || unqualified) {
                    (
                        ExprNode::Column(ColumnNameExpr {
                            corr_agg_placeholder: false,
                            schema: c.schema.clone(),
                            table: Some(to_table.to_string()),
                            name: to_name.to_string(),
                        }),
                        true,
                    )
                } else {
                    (expr.clone(), false)
                }
            }
            ExprNode::Binary(b) => {
                let (left, lc) = walk(&b.left, from_table, from_name, to_table, to_name);
                let (right, rc) = walk(&b.right, from_table, from_name, to_table, to_name);
                (
                    ExprNode::Binary(BinaryOpExpr {
                        op: b.op,
                        left: Box::new(left),
                        right: Box::new(right),
                        single_cnf_item: b.single_cnf_item,
                    }),
                    lc || rc,
                )
            }
            ExprNode::Unary(u) => {
                let (inner, changed) = walk(&u.expr, from_table, from_name, to_table, to_name);
                (
                    ExprNode::Unary(UnaryOpExpr {
                        op: u.op,
                        expr: Box::new(inner),
                    }),
                    changed,
                )
            }
            ExprNode::Func(f) => {
                let mut changed = false;
                let args = f
                    .args
                    .iter()
                    .map(|arg| {
                        let (new, c) = walk(arg, from_table, from_name, to_table, to_name);
                        changed |= c;
                        new
                    })
                    .collect();
                let mut f = f.clone();
                f.args = args;
                (ExprNode::Func(f), changed)
            }
            ExprNode::Cast(c) => {
                let (inner, changed) = walk(&c.expr, from_table, from_name, to_table, to_name);
                (
                    ExprNode::Cast(FuncCastExpr {
                        expr: Box::new(inner),
                        target: c.target.clone(),
                        json: c.json,
                    }),
                    changed,
                )
            }
            ExprNode::InList(l) => {
                let (base, mut changed) = walk(&l.expr, from_table, from_name, to_table, to_name);
                let list = l
                    .list
                    .iter()
                    .map(|item| {
                        let (new, c) = walk(item, from_table, from_name, to_table, to_name);
                        changed |= c;
                        new
                    })
                    .collect();
                (
                    ExprNode::InList(InListExpr {
                        expr: Box::new(base),
                        not: l.not,
                        list,
                    }),
                    changed,
                )
            }
            ExprNode::Between(b) => {
                let (base, c1) = walk(&b.expr, from_table, from_name, to_table, to_name);
                let (low, c2) = walk(&b.low, from_table, from_name, to_table, to_name);
                let (high, c3) = walk(&b.high, from_table, from_name, to_table, to_name);
                (
                    ExprNode::Between(BetweenExpr {
                        expr: Box::new(base),
                        not: b.not,
                        low: Box::new(low),
                        high: Box::new(high),
                    }),
                    c1 || c2 || c3,
                )
            }
            ExprNode::Like(l) => {
                let (base, c1) = walk(&l.expr, from_table, from_name, to_table, to_name);
                let (pattern, c2) = walk(&l.pattern, from_table, from_name, to_table, to_name);
                (
                    ExprNode::Like(PatternLikeExpr {
                        expr: Box::new(base),
                        not: l.not,
                        pattern: Box::new(pattern),
                        ci: l.ci,
                    }),
                    c1 || c2,
                )
            }
            ExprNode::IsNull(n) => {
                let (inner, changed) = walk(&n.expr, from_table, from_name, to_table, to_name);
                (
                    ExprNode::IsNull(IsNullExpr {
                        expr: Box::new(inner),
                        not: n.not,
                    }),
                    changed,
                )
            }
            ExprNode::Case(c) => {
                let mut changed = false;
                let operand = c.operand.as_ref().map(|op| {
                    let (new, ch) = walk(op, from_table, from_name, to_table, to_name);
                    changed |= ch;
                    Box::new(new)
                });
                let when_then = c
                    .when_then
                    .iter()
                    .map(|(w, t)| {
                        let (nw, cw) = walk(w, from_table, from_name, to_table, to_name);
                        let (nt, ct) = walk(t, from_table, from_name, to_table, to_name);
                        changed |= cw || ct;
                        (nw, nt)
                    })
                    .collect();
                let else_expr = c.else_expr.as_ref().map(|e| {
                    let (ne, ce) = walk(e, from_table, from_name, to_table, to_name);
                    changed |= ce;
                    Box::new(ne)
                });
                (
                    ExprNode::Case(CaseExpr {
                        operand,
                        when_then,
                        else_expr,
                    }),
                    changed,
                )
            }
            ExprNode::Row(r) => {
                let mut changed = false;
                let exprs = r
                    .exprs
                    .iter()
                    .map(|item| {
                        let (new, c) = walk(item, from_table, from_name, to_table, to_name);
                        changed |= c;
                        new
                    })
                    .collect();
                (ExprNode::Row(RowExpr { exprs }), changed)
            }
            other => (other.clone(), false),
        }
    }
    let (out, changed) = walk(expr, from_table, from_name, to_table, to_name);
    changed.then_some(out)
}

/// Mirror a single-side predicate across an inner-join equality
/// (`PropagateConstant` `propagateColumnEQ`): substitute `from` with `to`
/// (bound to `to_alias`). `length(col)` is left untouched, matching TiDB's
/// PAD SPACE guard (issue #53730), which is what keeps
/// `or(eq(length(a), 5), lt(a, 'x'))` partly substituted.
fn mirror_predicate_across_key(
    pred: &ExprNode,
    from: &str,
    to: &str,
    from_alias: &str,
    to_alias: &str,
) -> Option<ExprNode> {
    use sealdb_parser::ast::expressions::{
        BinaryOpExpr, ColumnNameExpr, ExprNode, FuncCastExpr, UnaryOpExpr,
    };
    /// Bind the source-side columns of a kept subtree (`length(code)`) to the
    /// source input alias so EXPLAIN renders `t1.code`, not the default `t`.
    fn qualify(expr: &ExprNode, alias: &str) -> Option<ExprNode> {
        match expr {
            ExprNode::Column(c) => {
                if c.table.is_some() {
                    return None;
                }
                let mut c = c.clone();
                c.table = Some(alias.to_string());
                Some(ExprNode::Column(c))
            }
            ExprNode::Binary(b) => {
                let left = qualify(&b.left, alias);
                let right = qualify(&b.right, alias);
                if left.is_none() && right.is_none() {
                    return None;
                }
                Some(ExprNode::Binary(BinaryOpExpr {
                    op: b.op,
                    left: Box::new(left.unwrap_or_else(|| b.left.as_ref().clone())),
                    right: Box::new(right.unwrap_or_else(|| b.right.as_ref().clone())),
                    single_cnf_item: b.single_cnf_item,
                }))
            }
            ExprNode::Unary(u) => qualify(&u.expr, alias).map(|inner| {
                ExprNode::Unary(UnaryOpExpr {
                    op: u.op,
                    expr: Box::new(inner),
                })
            }),
            ExprNode::Cast(c) => qualify(&c.expr, alias).map(|inner| {
                ExprNode::Cast(FuncCastExpr {
                    expr: Box::new(inner),
                    target: c.target.clone(),
                    json: c.json,
                })
            }),
            ExprNode::IsNull(n) => qualify(&n.expr, alias).map(|inner| {
                let mut n = n.clone();
                n.expr = Box::new(inner);
                ExprNode::IsNull(n)
            }),
            ExprNode::Func(f) => {
                let mut changed = false;
                let args: Vec<ExprNode> = f
                    .args
                    .iter()
                    .map(|arg| match qualify(arg, alias) {
                        Some(new) => {
                            changed = true;
                            new
                        }
                        None => arg.clone(),
                    })
                    .collect();
                if !changed {
                    return None;
                }
                let mut f = f.clone();
                f.args = args;
                Some(ExprNode::Func(f))
            }
            _ => None,
        }
    }
    match pred {
        ExprNode::Column(c) => {
            if c.name.eq_ignore_ascii_case(from) {
                return Some(ExprNode::Column(ColumnNameExpr {
                    corr_agg_placeholder: false,
                    schema: c.schema.clone(),
                    table: Some(to_alias.to_string()),
                    name: to.to_string(),
                }));
            }
            qualify(pred, from_alias)
        }
        // PAD SPACE / collation guard: never rewrite the argument of `length`,
        // but still bind its columns to the source input.
        ExprNode::Func(f) if f.name.eq_ignore_ascii_case("length") => {
            qualify(&ExprNode::Func(f.clone()), from_alias)
        }
        ExprNode::InList(list) => {
            let expr = mirror_predicate_across_key(&list.expr, from, to, from_alias, to_alias);
            let mut changed = expr.is_some();
            let items: Vec<ExprNode> = list
                .list
                .iter()
                .map(|item| {
                    match mirror_predicate_across_key(item, from, to, from_alias, to_alias) {
                        Some(new) => {
                            changed = true;
                            new
                        }
                        None => item.clone(),
                    }
                })
                .collect();
            if !changed {
                return None;
            }
            let mut list = list.clone();
            list.expr = Box::new(expr.unwrap_or_else(|| (*list.expr).clone()));
            list.list = items;
            Some(ExprNode::InList(list))
        }
        ExprNode::Binary(b) => {
            let left = mirror_predicate_across_key(&b.left, from, to, from_alias, to_alias);
            let right = mirror_predicate_across_key(&b.right, from, to, from_alias, to_alias);
            if left.is_none() && right.is_none() {
                return None;
            }
            Some(ExprNode::Binary(BinaryOpExpr {
                op: b.op,
                left: Box::new(left.unwrap_or_else(|| b.left.as_ref().clone())),
                right: Box::new(right.unwrap_or_else(|| b.right.as_ref().clone())),
                single_cnf_item: b.single_cnf_item,
            }))
        }
        ExprNode::Unary(u) => mirror_predicate_across_key(&u.expr, from, to, from_alias, to_alias)
            .map(|inner| {
                ExprNode::Unary(UnaryOpExpr {
                    op: u.op,
                    expr: Box::new(inner),
                })
            }),
        ExprNode::Cast(c) => mirror_predicate_across_key(&c.expr, from, to, from_alias, to_alias)
            .map(|inner| {
                ExprNode::Cast(FuncCastExpr {
                    expr: Box::new(inner),
                    target: c.target.clone(),
                    json: c.json,
                })
            }),
        ExprNode::IsNull(n) => mirror_predicate_across_key(&n.expr, from, to, from_alias, to_alias)
            .map(|inner| {
                let mut n = n.clone();
                n.expr = Box::new(inner);
                ExprNode::IsNull(n)
            }),
        ExprNode::Func(f) => {
            let mut changed = false;
            let args: Vec<ExprNode> = f
                .args
                .iter()
                .map(
                    |arg| match mirror_predicate_across_key(arg, from, to, from_alias, to_alias) {
                        Some(new) => {
                            changed = true;
                            new
                        }
                        None => arg.clone(),
                    },
                )
                .collect();
            if !changed {
                return None;
            }
            let mut f = f.clone();
            f.args = args;
            Some(ExprNode::Func(f))
        }
        _ => None,
    }
}

/// `col = col` with one column on each side, rewritten to qualified column
/// references so the executor can build the hash key.
fn qualify_cross_equality(
    expr: &ExprNode,
    left_map: &std::collections::HashMap<String, Vec<String>>,
    right_map: &std::collections::HashMap<String, Vec<String>>,
    left_tables: &std::collections::HashSet<String>,
    right_tables: &std::collections::HashSet<String>,
) -> Option<ExprNode> {
    let ExprNode::Binary(binary) = expr else {
        return None;
    };
    if binary.op != sealdb_parser::opcode::Op::Eq {
        return None;
    }
    // Row comparisons (`(a, b) = (c, d)`) are not scalar hash keys: they must
    // stay a residual filter and be evaluated column by column.
    if matches!(binary.left.as_ref(), ExprNode::Row(_))
        || matches!(binary.right.as_ref(), ExprNode::Row(_))
    {
        return None;
    }
    // Expression keys (`t1.a + 1 = t2.a + 1`): each side must resolve wholly
    // to one join input, and the two expressions to opposite inputs. Their
    // columns are already qualified, so the predicate can become the hash key
    // unchanged.
    if !matches!(
        (binary.left.as_ref(), binary.right.as_ref()),
        (ExprNode::Column(_), ExprNode::Column(_))
    ) {
        let left_owner = expr_owned_by_side(&binary.left, left_map, left_tables)
            .or_else(|| expr_owned_by_side(&binary.left, right_map, right_tables))?;
        let right_owner = expr_owned_by_side(&binary.right, left_map, left_tables)
            .or_else(|| expr_owned_by_side(&binary.right, right_map, right_tables))?;
        let cross = (left_tables.contains(&left_owner) && right_tables.contains(&right_owner))
            || (right_tables.contains(&left_owner) && left_tables.contains(&right_owner));
        if !cross {
            return None;
        }
        return Some(expr.clone());
    }
    let (ExprNode::Column(l), ExprNode::Column(r)) = (binary.left.as_ref(), binary.right.as_ref())
    else {
        return None;
    };
    let (l_left, l_right) = (
        owner_of(l.table.as_deref(), &l.name, left_map, left_tables),
        owner_of(l.table.as_deref(), &l.name, right_map, right_tables),
    );
    let (r_left, r_right) = (
        owner_of(r.table.as_deref(), &r.name, left_map, left_tables),
        owner_of(r.table.as_deref(), &r.name, right_map, right_tables),
    );
    // Each column must be owned by exactly one side, and the two columns must
    // sit on opposite sides for this to be a usable hash key.
    let (l_owner, r_owner) = match (l_left, l_right, r_left, r_right) {
        (Some(l), None, None, Some(r)) => (Some(l), Some(r)),
        (None, Some(l), Some(r), None) => (Some(l), Some(r)),
        _ => return None,
    };
    let mut new = binary.clone();
    let mut left_col = l.clone();
    left_col.table = l_owner;
    let mut right_col = r.clone();
    right_col.table = r_owner;
    new.left = Box::new(ExprNode::Column(left_col));
    new.right = Box::new(ExprNode::Column(right_col));
    Some(ExprNode::Binary(new))
}

/// TiDB derived predicates across an inner-join equality key.
///
/// For each `a = b` in `ON` every single-side conjunct on `a` is mirrored onto
/// `b` (and vice versa), which is why unanalyzed TiDB plans show the same
/// filter on both sides of a join. The mirrored column is bound to the alias
/// that owns it inside the target subtree.
#[allow(clippy::too_many_arguments)]
/// TiDB `DeriveOtherConditions` / `deriveNotNullExpr`: a cross-side comparison
/// (`lt(t1.c_str, t2.c_str)`) rejects NULLs on each nullable column it reads.
fn derive_other_not_null(
    others: &[ExprNode],
    left_map: &std::collections::HashMap<String, Vec<String>>,
    right_map: &std::collections::HashMap<String, Vec<String>>,
    left_table: &str,
    right_table: &str,
    is: Option<&InfoSchema>,
    current_db: &str,
) -> (Vec<ExprNode>, Vec<ExprNode>) {
    use sealdb_parser::ast::expressions::{ColumnNameExpr, ExprNode, IsNullExpr, UnaryOpExpr};
    use sealdb_parser::opcode::Op;

    fn not_null(table: &str, name: &str) -> ExprNode {
        ExprNode::Unary(UnaryOpExpr {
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
        })
    }
    fn column_nullable(is: Option<&InfoSchema>, current_db: &str, table: &str, name: &str) -> bool {
        let Some(is) = is else {
            return true;
        };
        let info = statement_table_info(Some(is), current_db, table).or_else(|| {
            is.all_schemas()
                .into_iter()
                .find_map(|db| is.table_by_name(db.name.o(), table))
        });
        let Some(info) = info else {
            return true;
        };
        let in_pk = info.indices.iter().any(|idx| {
            idx.primary
                && idx
                    .columns
                    .iter()
                    .any(|c| c.name.o().eq_ignore_ascii_case(name))
        });
        if in_pk {
            return false;
        }
        info.columns
            .iter()
            .find(|c| c.name.o().eq_ignore_ascii_case(name))
            .is_none_or(|c| c.field_type.flag & 1 == 0)
    }
    fn owns(
        map: &std::collections::HashMap<String, Vec<String>>,
        name: &str,
        fallback: &str,
    ) -> Option<String> {
        match map.get(&name.to_ascii_lowercase()) {
            Some(owners) if owners.len() == 1 => Some(owners[0].clone()),
            Some(_) => None,
            None if map.is_empty() => Some(fallback.to_string()),
            None => None,
        }
    }

    let mut dl = Vec::new();
    let mut dr = Vec::new();
    for expr in others {
        let ExprNode::Binary(bin) = expr else {
            continue;
        };
        // Only comparisons (`lt` / `gt` / …); equalities are join keys.
        if !matches!(bin.op, Op::Lt | Op::Le | Op::Gt | Op::Ge | Op::Ne) {
            continue;
        }
        let (ExprNode::Column(a), ExprNode::Column(b)) = (bin.left.as_ref(), bin.right.as_ref())
        else {
            continue;
        };
        for col in [a, b] {
            let name = &col.name;
            let alias = col
                .table
                .clone()
                .or_else(|| owns(left_map, name, left_table))
                .or_else(|| owns(right_map, name, right_table));
            let Some(alias) = alias else {
                continue;
            };
            let on_left = alias.eq_ignore_ascii_case(left_table)
                || left_map
                    .get(&name.to_ascii_lowercase())
                    .is_some_and(|owners| owners.iter().any(|o| o.eq_ignore_ascii_case(&alias)));
            let on_right = alias.eq_ignore_ascii_case(right_table)
                || right_map
                    .get(&name.to_ascii_lowercase())
                    .is_some_and(|owners| owners.iter().any(|o| o.eq_ignore_ascii_case(&alias)));
            if !column_nullable(is, current_db, &alias, name) {
                continue;
            }
            let reject = not_null(&alias, name);
            if on_left
                && !dl
                    .iter()
                    .any(|e: &ExprNode| e.restore_string() == reject.restore_string())
            {
                dl.push(reject.clone());
            }
            if on_right
                && !dr
                    .iter()
                    .any(|e: &ExprNode| e.restore_string() == reject.restore_string())
            {
                dr.push(reject);
            }
        }
    }
    (dl, dr)
}

#[allow(clippy::too_many_arguments)]
fn derive_equal_cond_preds(
    on: &ExprNode,
    left_map: &std::collections::HashMap<String, Vec<String>>,
    right_map: &std::collections::HashMap<String, Vec<String>>,
    left_tables: &std::collections::HashSet<String>,
    right_tables: &std::collections::HashSet<String>,
    left_table: &str,
    right_table: &str,
    left_single: bool,
    right_single: bool,
    left_preds: &[ExprNode],
    right_preds: &[ExprNode],
    is: Option<&InfoSchema>,
    current_db: &str,
    aliases: &QueryAliases,
) -> (Vec<ExprNode>, Vec<ExprNode>) {
    use sealdb_parser::ast::expressions::{BinaryOpExpr, ColumnNameExpr, ExprNode, UnaryOpExpr};

    fn single_col(e: &ExprNode) -> Option<ColumnNameExpr> {
        match e {
            ExprNode::Column(c) => Some(c.clone()),
            ExprNode::Binary(b) => match (b.left.as_ref(), b.right.as_ref()) {
                (ExprNode::Column(c), other) | (other, ExprNode::Column(c))
                    if other.referenced_columns().is_empty() =>
                {
                    Some(c.clone())
                }
                _ => None,
            },
            ExprNode::Unary(u) => single_col(&u.expr),
            _ => None,
        }
    }
    /// An alias-loaded subtree may be absent from the infoschema (the alias
    /// itself is not a table name); an empty map then means "unknown", not
    /// "not owned".
    fn owns(
        map: &std::collections::HashMap<String, Vec<String>>,
        name: &str,
        single: bool,
    ) -> bool {
        single || map.is_empty() || map.contains_key(&name.to_ascii_lowercase())
    }
    /// Alias that owns `name` in the given subtree (`None` → cannot derive).
    /// Falls back to the join side's own alias when columns are unresolvable.
    fn alias_for(
        map: &std::collections::HashMap<String, Vec<String>>,
        name: &str,
        fallback: &str,
        single: bool,
    ) -> Option<String> {
        if single {
            return Some(fallback.to_string());
        }
        match map.get(&name.to_ascii_lowercase()) {
            Some(owners) if owners.len() == 1 => Some(owners[0].clone()),
            Some(_) => None,
            None if map.is_empty() => Some(fallback.to_string()),
            None => None,
        }
    }
    fn replace(e: &ExprNode, from: &str, to: &str, alias: &str) -> Option<ExprNode> {
        if e.referenced_columns().is_empty() {
            return Some(e.clone());
        }
        match e {
            ExprNode::Column(c) if c.name.eq_ignore_ascii_case(from) => {
                Some(ExprNode::Column(ColumnNameExpr {
                    corr_agg_placeholder: false,
                    schema: None,
                    table: Some(alias.to_string()),
                    name: to.to_string(),
                }))
            }
            ExprNode::Binary(b) => Some(ExprNode::Binary(BinaryOpExpr {
                op: b.op,
                left: Box::new(replace(&b.left, from, to, alias)?),
                right: Box::new(replace(&b.right, from, to, alias)?),
                single_cnf_item: false,
            })),
            ExprNode::Unary(u) => Some(ExprNode::Unary(UnaryOpExpr {
                op: u.op,
                expr: Box::new(replace(&u.expr, from, to, alias)?),
            })),
            ExprNode::IsNull(n) => Some(ExprNode::IsNull(
                sealdb_parser::ast::expressions::IsNullExpr {
                    expr: Box::new(replace(&n.expr, from, to, alias)?),
                    not: n.not,
                },
            )),
            _ => None,
        }
    }

    let belongs_to = |c: &ColumnNameExpr,
                      map: &std::collections::HashMap<String, Vec<String>>,
                      tables: &std::collections::HashSet<String>,
                      single: bool| {
        if c.table.is_some() {
            owner_of(c.table.as_deref(), &c.name, map, tables).is_some()
        } else {
            owns(map, &c.name, single)
        }
    };

    let mut dl = Vec::new();
    let mut dr = Vec::new();
    for item in on.split_cnf() {
        let ExprNode::Binary(bin) = &item else {
            continue;
        };
        if bin.op != sealdb_parser::opcode::Op::Eq {
            continue;
        }
        let (ExprNode::Column(a), ExprNode::Column(b)) = (bin.left.as_ref(), bin.right.as_ref())
        else {
            continue;
        };
        // Orient the key endpoints by which join input actually owns each
        // column. Matching only column names can pick the wrong endpoint when
        // both inputs have a column with that name (`t1.b = t2.a` with a
        // predicate on `t2.b` must not mirror onto `t1.a`).
        let a_left = owner_of(a.table.as_deref(), &a.name, left_map, left_tables);
        let a_right = owner_of(a.table.as_deref(), &a.name, right_map, right_tables);
        let b_left = owner_of(b.table.as_deref(), &b.name, left_map, left_tables);
        let b_right = owner_of(b.table.as_deref(), &b.name, right_map, right_tables);
        let mut left_to_right: Vec<(String, String)> = Vec::new();
        let mut right_to_left: Vec<(String, String)> = Vec::new();
        if a_left.is_some() && b_right.is_some() {
            left_to_right.push((a.name.clone(), b.name.clone()));
            right_to_left.push((b.name.clone(), a.name.clone()));
        }
        if b_left.is_some() && a_right.is_some() {
            left_to_right.push((b.name.clone(), a.name.clone()));
            right_to_left.push((a.name.clone(), b.name.clone()));
        }
        if left_to_right.is_empty() && right_to_left.is_empty() {
            // Unresolved subtree columns: keep the historical name-based
            // inference, deduplicating self-joins (`a` and `b` share a name).
            left_to_right.push((a.name.clone(), b.name.clone()));
            right_to_left.push((b.name.clone(), a.name.clone()));
            if !a.name.eq_ignore_ascii_case(&b.name) {
                left_to_right.push((b.name.clone(), a.name.clone()));
                right_to_left.push((a.name.clone(), b.name.clone()));
            }
        }
        for p in left_preds {
            let Some(c) = single_col(p) else { continue };
            if !belongs_to(&c, left_map, left_tables, left_single) {
                continue;
            }
            for (from, to) in &left_to_right {
                if !c.name.eq_ignore_ascii_case(from) {
                    continue;
                }
                let Some(alias) = alias_for(right_map, to, right_table, right_single) else {
                    continue;
                };
                if !equal_mirror_collation_allowed(is, current_db, left_table, from, &alias, to)
                    || !mirror_predicate_collation_compatible(
                        p, left_table, from, &alias, to, is, current_db, aliases,
                    )
                {
                    continue;
                }
                if let Some(d) = replace(p, from, to, &alias) {
                    dr.push(d);
                }
            }
        }
        for p in right_preds {
            let Some(c) = single_col(p) else { continue };
            if !belongs_to(&c, right_map, right_tables, right_single) {
                continue;
            }
            for (from, to) in &right_to_left {
                if !c.name.eq_ignore_ascii_case(from) {
                    continue;
                }
                let Some(alias) = alias_for(left_map, to, left_table, left_single) else {
                    continue;
                };
                if !equal_mirror_collation_allowed(is, current_db, right_table, from, &alias, to)
                    || !mirror_predicate_collation_compatible(
                        p,
                        right_table,
                        from,
                        &alias,
                        to,
                        is,
                        current_db,
                        aliases,
                    )
                {
                    continue;
                }
                if let Some(d) = replace(p, from, to, &alias) {
                    dl.push(d);
                }
            }
        }
    }
    (dl, dr)
}

/// TiDB `tryToReplaceCond` collation guard for a mirrored join predicate: the
/// derived `to_col = <expr>` compares under the join key's derived collation,
/// so it may only be pushed when that is `to_col`'s own collation. A
/// `utf8mb4_general_ci` join key would otherwise filter a `utf8_bin` column
/// with byte semantics (`t1.a = 'a'` dropping `'A'` from `t2`).
fn equal_mirror_collation_allowed(
    is: Option<&InfoSchema>,
    current_db: &str,
    from_table: &str,
    from_col: &str,
    to_table: &str,
    to_col: &str,
) -> bool {
    use crate::core::planbuilder::{derive_join_collation, is_collated_string};
    let Some(is) = is else {
        return true;
    };
    let lookup = |table: &str, column: &str| {
        is.table_by_name(current_db, table)
            .and_then(|info| {
                info.columns
                    .iter()
                    .find(|c| c.name.o().eq_ignore_ascii_case(column))
            })
            .map(|c| &c.field_type)
    };
    let (Some(from_ft), Some(to_ft)) = (lookup(from_table, from_col), lookup(to_table, to_col))
    else {
        return true;
    };
    if !is_collated_string(from_ft) || !is_collated_string(to_ft) {
        return true;
    }
    match derive_join_collation(from_ft, to_ft) {
        Some(collation) => collation.eq_ignore_ascii_case(&to_ft.collate),
        None => true,
    }
}

/// First explicit `COLLATE` name carried by an expression, if any.
fn explicit_collation_name(expr: &ExprNode) -> Option<String> {
    match expr {
        ExprNode::Func(func) => {
            if func.name.eq_ignore_ascii_case("__collate")
                && let Some(ExprNode::Value(value)) = func.args.get(1)
                && let Datum::Bytes(bytes) = &value.datum
            {
                return Some(String::from_utf8_lossy(bytes).into_owned());
            }
            func.args.iter().find_map(explicit_collation_name)
        }
        ExprNode::Binary(bin) => {
            explicit_collation_name(&bin.left).or_else(|| explicit_collation_name(&bin.right))
        }
        ExprNode::Unary(unary) => explicit_collation_name(&unary.expr),
        ExprNode::Cast(cast) => explicit_collation_name(&cast.expr),
        ExprNode::IsNull(is_null) => explicit_collation_name(&is_null.expr),
        ExprNode::InList(list) => explicit_collation_name(&list.expr)
            .or_else(|| list.list.iter().find_map(explicit_collation_name)),
        ExprNode::Between(between) => explicit_collation_name(&between.expr)
            .or_else(|| explicit_collation_name(&between.low))
            .or_else(|| explicit_collation_name(&between.high)),
        ExprNode::Like(like) => {
            explicit_collation_name(&like.expr).or_else(|| explicit_collation_name(&like.pattern))
        }
        _ => None,
    }
}

/// A predicate with an explicit `COLLATE` compares under that collation, so
/// mirroring it across `from_col = to_col` is only sound when the join key
/// itself compares under the same collation. Otherwise a binary-collated range
/// (`t2.b >= 'a' collate utf8mb4_bin`) mirrored onto a `utf8mb4_general_ci`
/// key drops rows whose equal key value differs in case/order.
#[allow(clippy::too_many_arguments)]
fn mirror_predicate_collation_compatible(
    pred: &ExprNode,
    from_table: &str,
    from_col: &str,
    to_table: &str,
    to_col: &str,
    is: Option<&InfoSchema>,
    current_db: &str,
    aliases: &QueryAliases,
) -> bool {
    use crate::core::planbuilder::{derive_join_collation, is_collated_string};
    let Some(explicit) = explicit_collation_name(pred) else {
        return true;
    };
    let Some(is) = is else {
        return true;
    };
    let lookup = |table: &str, column: &str| {
        let physical = aliased_table(table, aliases);
        is.table_by_name(current_db, physical)
            .and_then(|info| {
                info.columns
                    .iter()
                    .find(|c| c.name.o().eq_ignore_ascii_case(column))
            })
            .map(|c| &c.field_type)
    };
    let (Some(from_ft), Some(to_ft)) = (lookup(from_table, from_col), lookup(to_table, to_col))
    else {
        return true;
    };
    if !is_collated_string(from_ft) || !is_collated_string(to_ft) {
        return true;
    }
    match derive_join_collation(from_ft, to_ft) {
        Some(collation) => collation.eq_ignore_ascii_case(&explicit),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sealdb_parser::ast::expressions::{BinaryOpExpr, ColumnNameExpr, ValueExpr};
    use sealdb_parser::opcode::Op;

    fn col_eq(table: &str, name: &str, value: i64) -> ExprNode {
        ExprNode::Binary(BinaryOpExpr {
            op: Op::Eq,
            left: Box::new(ExprNode::Column(ColumnNameExpr {
                corr_agg_placeholder: false,
                schema: None,
                table: Some(table.to_string()),
                name: name.to_string(),
            })),
            right: Box::new(ExprNode::Value(ValueExpr {
                datum: Datum::I64(value),
            })),
            single_cnf_item: false,
        })
    }

    #[test]
    fn test_push_into_table_reader() {
        let plan = predicate_push_down(
            PhysicalPlan::table_reader("t", Vec::new()),
            &col_eq("t", "id", 1),
            None,
            "db1",
        );
        match plan {
            PhysicalPlan::TableReader {
                pushed: Some(filter),
                ..
            } => assert!(filter.restore_string().contains("id")),
            other => panic!("expected pushed TableReader, got {other:?}"),
        }
    }

    #[test]
    fn test_inner_join_splits_predicates() {
        let join = PhysicalPlan::HashJoin {
            not_in: false,
            in_rewrite: false,
            explain_meta: ExplainMeta::default(),
            tp: JoinType::Inner,
            left: Box::new(PhysicalPlan::table_reader("t1", Vec::new())),
            right: Box::new(PhysicalPlan::table_reader("t2", Vec::new())),
            left_table: "t1".to_string(),
            right_table: "t2".to_string(),
            on: col_eq("t1", "id", 1),
        };
        let filter =
            ExprNode::compose_cnf(vec![col_eq("t1", "id", 1), col_eq("t2", "id", 2)]).expect("and");
        let plan = predicate_push_down(join, &filter, None, "db1");
        let PhysicalPlan::HashJoin { left, right, .. } = plan else {
            panic!("expected hash join, got {plan:?}");
        };
        assert!(matches!(
            *left,
            PhysicalPlan::TableReader {
                pushed: Some(_),
                ..
            }
        ));
        assert!(matches!(
            *right,
            PhysicalPlan::TableReader {
                pushed: Some(_),
                ..
            }
        ));
    }

    fn col_cmp(table: &str, name: &str, op: Op, value: i64) -> ExprNode {
        ExprNode::Binary(BinaryOpExpr {
            op,
            left: Box::new(ExprNode::Column(ColumnNameExpr {
                corr_agg_placeholder: false,
                schema: None,
                table: Some(table.to_string()),
                name: name.to_string(),
            })),
            right: Box::new(ExprNode::Value(ValueExpr {
                datum: Datum::I64(value),
            })),
            single_cnf_item: false,
        })
    }

    fn col_is_null(table: &str, name: &str, not: bool) -> ExprNode {
        ExprNode::IsNull(sealdb_parser::ast::expressions::IsNullExpr {
            expr: Box::new(ExprNode::Column(ColumnNameExpr {
                corr_agg_placeholder: false,
                schema: None,
                table: Some(table.to_string()),
                name: name.to_string(),
            })),
            not,
        })
    }

    fn right_join() -> PhysicalPlan {
        PhysicalPlan::HashJoin {
            not_in: false,
            in_rewrite: false,
            explain_meta: ExplainMeta::default(),
            tp: JoinType::RightOuter,
            left: Box::new(PhysicalPlan::table_reader("t1", Vec::new())),
            right: Box::new(PhysicalPlan::table_reader("t2", Vec::new())),
            left_table: "t1".to_string(),
            right_table: "t2".to_string(),
            on: col_eq("t1", "id", 1),
        }
    }

    #[test]
    fn test_null_rejecting_on_null_supplying_side_turns_inner() {
        // `t1 RIGHT JOIN t2 … WHERE t1.id > 0`: `t1` is null-supplying, and the
        // predicate rejects the padded NULL row, so TiDB simplifies to an inner
        // join and pushes it into `t1`.
        let filter = col_cmp("t1", "id", Op::Gt, 0);
        let plan = predicate_push_down(right_join(), &filter, None, "db1");
        let PhysicalPlan::HashJoin {
            tp, left, right, ..
        } = plan
        else {
            panic!("expected hash join, got {plan:?}");
        };
        assert!(
            matches!(tp, JoinType::Inner),
            "expected inner join, got {tp:?}"
        );
        assert!(matches!(
            *left,
            PhysicalPlan::TableReader {
                pushed: Some(_),
                ..
            }
        ));
        assert!(matches!(
            *right,
            PhysicalPlan::TableReader { pushed: None, .. }
        ));
    }

    #[test]
    fn test_null_accepting_predicate_stays_above_right_join() {
        // `t1 RIGHT JOIN t2 … WHERE t1.id IS NULL` keeps the padded rows, so
        // the predicate must stay above the outer join.
        let filter = col_is_null("t1", "id", false);
        let plan = predicate_push_down(right_join(), &filter, None, "db1");
        let PhysicalPlan::Selection { child, .. } = plan else {
            panic!("expected selection above the join, got {plan:?}");
        };
        let PhysicalPlan::HashJoin { tp, .. } = *child else {
            panic!("expected hash join, got {child:?}");
        };
        assert!(matches!(tp, JoinType::RightOuter), "got {tp:?}");
    }
}
