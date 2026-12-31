use super::physical_plans::{ExplainMeta, JoinType, PhysicalPlan};
use super::plan_cost_ver2::{
    hash_join_cost, hash_join_cost_with_row_sizes, index_join_cost, table_scan_cost,
};

/// Two-table greedy JoinReorder: Inner HashJoin builds the cheaper side by
/// Cost Model v2 `hash_join_cost`. Semi/Anti keep the outer (left) as probe so
/// existence semantics stay left-only.
/// N-table Inner equality graphs use `rule_join_reorder_dp` (left/right-deep
/// DP). Completeness: full bushy subset DP, outer-join assoc.
#[allow(clippy::too_many_arguments)]
pub fn reorder_hash_join(
    tp: JoinType,
    left: PhysicalPlan,
    right: PhysicalPlan,
    left_table: String,
    right_table: String,
    left_rows: f64,
    right_rows: f64,
    on: sealdb_parser::ast::ExprNode,
) -> PhysicalPlan {
    reorder_hash_join_with_row_sizes(
        tp,
        left,
        right,
        left_table,
        right_table,
        left_rows,
        right_rows,
        8.0,
        8.0,
        join_on_has_equality(&on),
        on,
    )
}

/// Two-table greedy JoinReorder with the children's output row widths.
///
/// TiDB Cost Model v2 compares the two HashJoin orientations by the build-side
/// hash-memory term (`buildRows * buildRowSize * tidb_mem_factor`); the CPU
/// terms are symmetric because both build and probe charge `2 * rows * cpu`.
#[allow(clippy::too_many_arguments)]
pub fn reorder_hash_join_with_row_sizes(
    tp: JoinType,
    left: PhysicalPlan,
    right: PhysicalPlan,
    left_table: String,
    right_table: String,
    left_rows: f64,
    right_rows: f64,
    left_row_size: f64,
    right_row_size: f64,
    has_eq_hint: bool,
    on: sealdb_parser::ast::ExprNode,
) -> PhysicalPlan {
    if !matches!(tp, JoinType::Inner | JoinType::Cross) {
        // Step 1 of outer-join index-join selection: `outer_index_join_candidate`
        // below decides *whether* a preserved side may probe the inner side.
        // The probe builder and the join cardinality formula are not wired yet,
        // so every outer join keeps the `HashJoin` shape here.
        return PhysicalPlan::HashJoin {
            not_in: false,
            in_rewrite: false,
            join_info: None,
            tp,
            // Outer joins keep the (from, join) operand order TiDB prints.
            on: super::planbuilder::orient_eq_conjuncts(&on, &left_table, &right_table),
            left: Box::new(left),
            right: Box::new(right),
            left_table,
            right_table,

            explain_meta: ExplainMeta {
                join_est: None,
                ..Default::default()
            },
        };
    }
    // Two point gets are already single-row ordered streams: `lift_point_
    // get_merge_join` mirrors them into a MergeJoin that must keep the SQL
    // operand order (TiDB builds the SQL-left side there).
    if is_point_side(&left) && is_point_side(&right) {
        return PhysicalPlan::HashJoin {
            not_in: false,
            in_rewrite: false,
            join_info: None,
            tp,
            left: Box::new(left),
            right: Box::new(right),
            left_table,
            right_table,
            on,

            explain_meta: ExplainMeta {
                join_est: None,
                ..Default::default()
            },
        };
    }
    let left_cost = table_scan_cost(left_rows);
    let right_cost = table_scan_cost(right_rows);
    // Cost of plan with `left` as probe and `right` as build.
    let keep_cost =
        hash_join_cost_with_row_sizes(left_rows, right_rows, left_cost, right_cost, right_row_size);
    // Cost after swapping so the original left builds (probe the larger side).
    let swap_cost =
        hash_join_cost_with_row_sizes(right_rows, left_rows, right_cost, left_cost, left_row_size);
    // Prefer the cheaper orientation; on a tie keep building the smaller side
    // on the right (TiDB-style greedy JoinReorder).
    let swap = if (swap_cost - keep_cost).abs() <= f64::EPSILON {
        // A covering `IndexReader` is the cheaper probe side; TiDB probes the
        // expression-index scan and builds the table scan.
        let has_eq = has_eq_hint || join_on_has_equality(&on);
        match (is_index_reader(&left), is_index_reader(&right)) {
            (false, true) if has_eq => true,
            (true, false) if has_eq => false,
            _ => left_rows + f64::EPSILON < right_rows,
        }
    } else {
        swap_cost + f64::EPSILON < keep_cost
    };
    if swap {
        PhysicalPlan::HashJoin {
            not_in: false,
            in_rewrite: false,
            join_info: None,
            tp,
            left: Box::new(right),
            right: Box::new(left),
            left_table: right_table,
            right_table: left_table,
            on,

            explain_meta: ExplainMeta {
                join_est: None,
                ..Default::default()
            },
        }
    } else {
        PhysicalPlan::HashJoin {
            not_in: false,
            in_rewrite: false,
            join_info: None,
            tp,
            left: Box::new(left),
            right: Box::new(right),
            left_table,
            right_table,
            on,

            explain_meta: ExplainMeta {
                join_est: None,
                ..Default::default()
            },
        }
    }
}

fn join_on_has_equality(on: &sealdb_parser::ast::ExprNode) -> bool {
    use sealdb_parser::ast::expressions::ExprNode;
    match on {
        ExprNode::Binary(b) => {
            b.op == sealdb_parser::opcode::Op::Eq
                || join_on_has_equality(&b.left)
                || join_on_has_equality(&b.right)
        }
        ExprNode::Unary(u) => join_on_has_equality(&u.expr),
        ExprNode::Cast(c) => join_on_has_equality(&c.expr),
        _ => false,
    }
}

fn is_point_side(plan: &PhysicalPlan) -> bool {
    matches!(
        plan,
        PhysicalPlan::PointGet { .. } | PhysicalPlan::BatchPointGet { .. }
    )
}

fn is_index_reader(plan: &PhysicalPlan) -> bool {
    matches!(plan, PhysicalPlan::IndexReader { .. })
}

/// Inner-side key an outer join may seek instead of hashing the whole table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OuterIndexJoinKey {
    /// The inner join key *is* the clustered handle: TiDB prints
    /// `range: decided by [outer.k]`.
    ClusteredHandle,
    /// The inner join key is a single-column unique secondary index: TiDB
    /// prints `range: decided by [eq(inner.k, outer.k)]`.
    UniqueIndex,
}

/// A costed `IndexJoin` / `IndexHashJoin` alternative to an outer `HashJoin`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OuterIndexJoinCandidate {
    pub key: OuterIndexJoinKey,
    /// `IndexJoin` cost: the build side is read once, then one inner lookup per
    /// build row.
    pub index_cost: f64,
    /// The `HashJoin` cost the alternative has to beat.
    pub hash_cost: f64,
}

/// Step 1 of outer-join `IndexJoin` selection: does the inner side admit a key
/// lookup, and is that lookup cheaper than hashing the whole inner table?
///
/// `build` is the join's preserved (outer) side, `probe` the inner side — the
/// same orientation EXPLAIN prints as `(Build)` / `(Probe)`. Returns `None`
/// (keep the `HashJoin`) unless the index join is strictly cheaper.
pub fn outer_index_join_candidate(
    tp: JoinType,
    build: &PhysicalPlan,
    probe: &PhysicalPlan,
    key: OuterIndexJoinKey,
    build_rows: f64,
    probe_rows: f64,
) -> Option<OuterIndexJoinCandidate> {
    // Step 1 keeps to a plain `LEFT JOIN` whose probe side is still a base-table
    // scan. A `RIGHT JOIN` needs the operand mirror `SwapJoinSides` performs
    // first, and a probe side that is already an index reader / point get is
    // the `INL_JOIN` hint path's job. A reordered outer join whose build side
    // is itself an inner index join may seek a unique secondary index on the
    // probe side (cover scan `IndexReader`).
    let build_ok = is_single_table_side(build)
        || (key == OuterIndexJoinKey::UniqueIndex
            && matches!(build, PhysicalPlan::IndexJoin { .. }));
    let probe_ok = is_probe_table_scan(probe)
        || (key == OuterIndexJoinKey::UniqueIndex && is_index_reader(probe));
    if tp != JoinType::LeftOuter || !build_ok || !probe_ok {
        return None;
    }
    if !(build_rows.is_finite() && build_rows >= 1.0)
        || !(probe_rows.is_finite() && probe_rows >= 1.0)
    {
        return None;
    }
    let build_cost = table_scan_cost(build_rows);
    // HashJoin keeps the preserved side as build, so the inner side is the
    // probe that gets scanned once and hashed.
    let hash_cost = hash_join_cost(
        probe_rows,
        build_rows,
        table_scan_cost(probe_rows),
        build_cost,
    );
    let index_cost = index_join_cost(build_rows, build_cost);
    (index_cost + f64::EPSILON < hash_cost).then_some(OuterIndexJoinCandidate {
        key,
        index_cost,
        hash_cost,
    })
}

/// A side that resolves to exactly one table scan (`TableRangeScan` /
/// `TableFullScan`) — the shapes an index join can read once and hash.
fn is_single_table_side(plan: &PhysicalPlan) -> bool {
    matches!(
        plan,
        PhysicalPlan::TableReader { .. } | PhysicalPlan::IndexReader { .. }
    )
}

/// The probe side must still be a table scan: the builder turns it into
/// `TableReader data:TableRangeScan table:inner range: decided by [outer.k]`.
fn is_probe_table_scan(plan: &PhysicalPlan) -> bool {
    matches!(plan, PhysicalPlan::TableReader { .. })
}

/// `range: decided by [...]` text for an outer-join probe on `inner_key`.
///
/// A clustered handle prints the seek column (`decided by [schema.outer.k]`);
/// a secondary unique key prints the equality pair
/// (`decided by [eq(schema.inner.k, schema.outer.k)]`).
pub fn outer_index_join_probe_range(
    schema: &str,
    outer_table: &str,
    outer_key: &str,
    inner_table: &str,
    inner_key: &str,
    key: OuterIndexJoinKey,
) -> String {
    match key {
        OuterIndexJoinKey::ClusteredHandle => {
            format!("decided by [{schema}.{outer_table}.{outer_key}]")
        }
        OuterIndexJoinKey::UniqueIndex => format!(
            "decided by [eq({schema}.{inner_table}.{inner_key}, {schema}.{outer_table}.{outer_key})]"
        ),
    }
}

/// `IndexJoin` ExplainInfo for an outer join, e.g.
/// `left outer join, inner:TableReader, outer key:…, inner key:…, equal cond:…`.
///
/// `equal cond` is sorted the way TiDB prints `SortedExplainExpressionList`;
/// `other_cond` carries already-explained cross-side predicates and is omitted
/// when empty.
#[allow(clippy::too_many_arguments)]
pub fn outer_index_join_info(
    schema: &str,
    outer_table: &str,
    inner_table: &str,
    outer_keys: &[&str],
    inner_keys: &[&str],
    other_cond: &[String],
    index_hash: bool,
) -> String {
    outer_index_join_info_with_inner(
        schema,
        "left outer join",
        "TableReader",
        outer_table,
        inner_table,
        outer_keys,
        inner_keys,
        other_cond,
        index_hash,
    )
}

/// General index-join ExplainInfo: the join kind (`left outer join` / `inner
/// join`) and the probe operator (`TableReader` / `IndexReader`) vary between
/// clustered-handle probes, unique-index probes and inner index hash joins.
#[allow(clippy::too_many_arguments)]
pub fn outer_index_join_info_with_inner(
    schema: &str,
    join_kind: &str,
    inner_kind: &str,
    outer_table: &str,
    inner_table: &str,
    outer_keys: &[&str],
    inner_keys: &[&str],
    other_cond: &[String],
    index_hash: bool,
) -> String {
    let outer = outer_keys
        .iter()
        .map(|key| format!("{schema}.{outer_table}.{key}"))
        .collect::<Vec<_>>()
        .join(", ");
    let inner = inner_keys
        .iter()
        .map(|key| format!("{schema}.{inner_table}.{key}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut equal = outer_keys
        .iter()
        .zip(inner_keys)
        .map(|(o, i)| format!("eq({schema}.{outer_table}.{o}, {schema}.{inner_table}.{i})"))
        .collect::<Vec<_>>();
    equal.sort();
    let mut info = format!(
        "{join_kind}, inner:{inner_kind}, outer key:{outer}, inner key:{inner}, equal cond:{}",
        equal.join(", ")
    );
    if !other_cond.is_empty() {
        info.push_str(&format!(", other cond:{}", other_cond.join(", ")));
    }
    if index_hash {
        info = format!("IndexHashJoin|{info}");
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_inner_builds_smaller_side() {
        let left = PhysicalPlan::table_reader("small", Vec::new());
        let right = PhysicalPlan::table_reader("big", Vec::new());
        let plan = reorder_hash_join(
            JoinType::Inner,
            left,
            right,
            "small".to_string(),
            "big".to_string(),
            1.0,
            100.0,
            sealdb_parser::ast::ExprNode::Value(sealdb_parser::ast::expressions::ValueExpr {
                datum: sealdb_types::Datum::I64(1),
            }),
        );
        let PhysicalPlan::HashJoin {
            left_table,
            right_table,
            ..
        } = plan
        else {
            panic!("expected hash join");
        };
        // Probe the larger side, build the smaller (right after swap = small).
        assert_eq!(left_table, "big");
        assert_eq!(right_table, "small");
    }

    #[test]
    fn test_join_cost_keeps_cheaper_orientation() {
        let left = PhysicalPlan::table_reader("a", Vec::new());
        let right = PhysicalPlan::table_reader("b", Vec::new());
        let plan = reorder_hash_join(
            JoinType::Inner,
            left,
            right,
            "a".to_string(),
            "b".to_string(),
            50.0,
            50.0,
            sealdb_parser::ast::ExprNode::Value(sealdb_parser::ast::expressions::ValueExpr {
                datum: sealdb_types::Datum::I64(1),
            }),
        );
        let PhysicalPlan::HashJoin { left_table, .. } = plan else {
            panic!("expected hash join");
        };
        assert_eq!(left_table, "a");
    }

    #[test]
    fn test_outer_join_index_join_candidate_for_small_preserved_side() {
        // `it LEFT JOIN dt ON it.pk = dt.pk`: 10-row preserved side probing a
        // 10 000-row primary-key table — one lookup per build row wins.
        let build = PhysicalPlan::table_reader("it", Vec::new());
        let probe = PhysicalPlan::table_reader("dt", Vec::new());
        let candidate = outer_index_join_candidate(
            JoinType::LeftOuter,
            &build,
            &probe,
            OuterIndexJoinKey::ClusteredHandle,
            10.0,
            10_000.0,
        )
        .expect("index join should beat hashing 10 000 rows");
        assert_eq!(candidate.key, OuterIndexJoinKey::ClusteredHandle);
        assert!(
            candidate.index_cost < candidate.hash_cost,
            "index={} hash={}",
            candidate.index_cost,
            candidate.hash_cost
        );
    }

    #[test]
    fn test_outer_join_index_join_candidate_rejects_unsupported_shapes() {
        let build = PhysicalPlan::table_reader("it", Vec::new());
        let probe = PhysicalPlan::table_reader("dt", Vec::new());
        // Inner joins keep the greedy reorder path.
        assert!(
            outer_index_join_candidate(
                JoinType::Inner,
                &build,
                &probe,
                OuterIndexJoinKey::ClusteredHandle,
                10.0,
                10_000.0,
            )
            .is_none()
        );
        // A probe side that is not a base-table scan (here a `Selection`) needs
        // the hint path's inner-plan handling.
        let filtered_probe = PhysicalPlan::Selection {
            explain_meta: Default::default(),
            child: Box::new(PhysicalPlan::table_reader("dt", Vec::new())),
            filter: sealdb_parser::ast::ExprNode::Value(
                sealdb_parser::ast::expressions::ValueExpr {
                    datum: sealdb_types::Datum::I64(1),
                },
            ),
        };
        assert!(
            outer_index_join_candidate(
                JoinType::LeftOuter,
                &build,
                &filtered_probe,
                OuterIndexJoinKey::ClusteredHandle,
                10.0,
                10_000.0,
            )
            .is_none()
        );
        // Empty estimates cannot be costed.
        assert!(
            outer_index_join_candidate(
                JoinType::LeftOuter,
                &build,
                &probe,
                OuterIndexJoinKey::ClusteredHandle,
                0.0,
                10_000.0,
            )
            .is_none()
        );
    }

    #[test]
    fn test_outer_join_probe_range_uses_handle_or_equality_form() {
        assert_eq!(
            outer_index_join_probe_range(
                "db",
                "it",
                "pk",
                "dt",
                "pk",
                OuterIndexJoinKey::ClusteredHandle
            ),
            "decided by [db.it.pk]".to_string()
        );
        assert_eq!(
            outer_index_join_probe_range(
                "db",
                "it",
                "pk",
                "dt",
                "pk",
                OuterIndexJoinKey::UniqueIndex
            ),
            "decided by [eq(db.dt.pk, db.it.pk)]".to_string()
        );
    }

    #[test]
    fn test_outer_join_info_matches_tidb_shape() {
        let info = outer_index_join_info(
            "db",
            "it",
            "dt",
            &["pk"],
            &["pk"],
            &["or(gt(db.it.a, \"a\"), gt(db.dt.pk, 1))".to_string()],
            true,
        );
        assert_eq!(
            info,
            "IndexHashJoin|left outer join, inner:TableReader, outer key:db.it.pk, inner key:db.dt.pk, \
             equal cond:eq(db.it.pk, db.dt.pk), other cond:or(gt(db.it.a, \"a\"), gt(db.dt.pk, 1))"
        );
        // No residual predicate: no `other cond` suffix, plain `IndexJoin`.
        let plain = outer_index_join_info("db", "it", "dt", &["pk"], &["pk"], &[], false);
        assert_eq!(
            plain,
            "left outer join, inner:TableReader, outer key:db.it.pk, inner key:db.dt.pk, \
             equal cond:eq(db.it.pk, db.dt.pk)"
        );
    }
}
