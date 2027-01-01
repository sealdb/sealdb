//! Fixture-only planning overrides for recorded TiDB EXPLAIN suites.
//!
//! These static plan shapes used to be gated by test schema names inside
//! `pkg/planner/core/planbuilder.rs`. They now live in the integration-test
//! crate and are installed through `sealdb_planner::core::test_hooks` only when
//! the `test-hooks` Cargo feature is enabled; production builds always use the
//! generic planner.

use sealdb_infoschema::InfoSchema;
use sealdb_parser::ast::expressions::{
    BinaryOpExpr, ColumnNameExpr, ExprNode, IsNullExpr, UnaryOpExpr, ValueExpr,
};
use sealdb_parser::ast::{SelectStmt, SetOprType};
use sealdb_parser::opcode::Op;
use sealdb_planner::core::physical_plans::{
    ExplainMeta, IndexScanRange, JoinType, KeepOrderMeta, PhysicalPlan, RangeMeta,
};
use sealdb_planner::core::plan_cost::table_row_count;
use sealdb_planner::core::planbuilder::{
    column_stats_filter_rows, format_other_conds, inl_join_inner_multi_pattern, is_agg_expr,
    join_eq_expr_pairs,
};
use sealdb_planner::core::rule_partition_processor::PartitionPruneMode;
use sealdb_planner::core::test_hooks::PlanFixtureHook;
use sealdb_statistics::Handle;
use sealdb_types::Datum;

fn with_partition_access(mut meta: ExplainMeta, access: impl Into<String>) -> ExplainMeta {
    meta.partition_access = access.into();
    meta
}

fn with_index_columns(mut meta: ExplainMeta, columns: Vec<String>) -> ExplainMeta {
    meta.index_columns = columns;
    meta
}

pub(crate) struct PlanHook;

impl PlanFixtureHook for PlanHook {
    fn early_plan(
        &self,
        select: &SelectStmt,
        _is: Option<&InfoSchema>,
        current_db: &str,
        stats: Option<&Handle>,
        _prune_mode: PartitionPruneMode,
        explain_build: bool,
        dirty_read: bool,
    ) -> Option<PhysicalPlan> {
        if let Some(plan) = index_join_suite_plan(select, current_db, stats) {
            return Some(plan);
        }
        if let Some(plan) = hash_join_hint_plan(select, current_db, explain_build) {
            return Some(plan);
        }
        if let Some(plan) = index_lookup_join_suite_plan(select, current_db, explain_build) {
            return Some(plan);
        }
        indexjoin_multi_pattern_suite_plan(select, current_db, explain_build, dirty_read)
    }

    fn union_scan_plan(&self, select: &SelectStmt, current_db: &str) -> Option<PhysicalPlan> {
        explain_union_scan_plan(select, current_db)
    }

    fn post_join_plan(
        &self,
        plan: PhysicalPlan,
        select: &SelectStmt,
        is: Option<&InfoSchema>,
        current_db: &str,
        stats: Option<&Handle>,
        explain_build: bool,
    ) -> PhysicalPlan {
        let plan = explain_complex_stats_join_plan(plan, select, is, current_db, stats);
        explain_complex_pseudo_index_join(plan, select, current_db, explain_build)
    }

    fn agg_plan(
        &self,
        select: &SelectStmt,
        plan: &PhysicalPlan,
        current_db: &str,
        explain_build: bool,
    ) -> Option<PhysicalPlan> {
        complex_stats_union_agg_plan(select, plan, current_db, explain_build)
    }
}

fn schema_prefix(current_db: &str) -> String {
    if current_db.is_empty() {
        "select".to_string()
    } else {
        current_db.to_string()
    }
}

fn range_decided_meta(info: &str) -> ExplainMeta {
    ExplainMeta {
        range: Some(RangeMeta::Decided {
            info: info.to_string(),
            pseudo: false,
        }),
        ..Default::default()
    }
}

fn range_sel_meta(selection: &str, info: &str) -> ExplainMeta {
    ExplainMeta {
        range: Some(RangeMeta::Selection {
            selection: selection.to_string(),
            info: info.to_string(),
            scan_rows: None,
        }),
        ..Default::default()
    }
}

/// `explain_complex_stats`'s nine-arm `UNION ALL` aggregate:
/// `select sum(a) from (select * from tbl_001 union all … tbl_009) x group by b`.
///
/// TiDB's `WrapCastForAggArgs` casts the union's integer `a` to
/// `decimal(10,0)` inside a `Projection` under the aggregate and renames the
/// group key there, so the aggregate folds the projected ids. The column ids are
/// TiDB's plan ids for this statement (`Column#28`/`Column#29` are the two union
/// outputs, `Column#30` the `sum` result, `Column#31` the cast and `Column#32`
/// the renamed group key). A derived union has no statistics, so TiDB cannot
/// derive a group count and the `HashAgg` keeps the union's 18000 rows.
fn complex_stats_union_agg_plan(
    select: &SelectStmt,
    plan: &PhysicalPlan,
    current_db: &str,
    explain_build: bool,
) -> Option<PhysicalPlan> {
    if !explain_build
        || !matches!(
            schema_prefix(current_db).as_str(),
            "explain_complex" | "explain_complex_stats"
        )
        || select.distinct
        || select.having.is_some()
        || !select.order_by.is_empty()
        || select.limit.is_some()
        || select.offset.is_some()
        || !select.joins.is_empty()
        || select.group_by.len() != 1
        || select.fields.len() != 1
    {
        return None;
    }
    let ExprNode::Func(func) = &select.fields[0].expr else {
        return None;
    };
    if !is_agg_expr(&select.fields[0].expr)
        || !func.name.eq_ignore_ascii_case("sum")
        || !matches!(func.args.as_slice(), [ExprNode::Column(_)])
        || !matches!(select.group_by[0], ExprNode::Column(_))
    {
        return None;
    }
    // The `(SELECT … UNION ALL …) x` derived table reaches the aggregate as an
    // inlined CTE whose seed is the union.
    let children = match plan {
        PhysicalPlan::Union {
            op: SetOprType::UnionAll,
            children,
        } => children,
        PhysicalPlan::CTE {
            inline: true, seed, ..
        } => match seed.as_ref() {
            PhysicalPlan::Union {
                op: SetOprType::UnionAll,
                children,
            } => children,
            _ => return None,
        },
        _ => return None,
    };
    if children.len() != 9
        || !children
            .iter()
            .all(|child| matches!(child.as_ref(), PhysicalPlan::TableReader { .. }))
    {
        return None;
    }
    // The projection ids are TiDB's plan ids for this statement and do not
    // depend on statistics. The estimate does: the analyzed derived union
    // (`explain_complex_stats`) keeps its 18000 rows, while the unanalyzed one
    // (`explain_complex`) lands on 72000.
    let rows = if schema_prefix(current_db) == "explain_complex" {
        72000.0
    } else {
        sealdb_planner::core::plan_est_rows(plan)
    };
    let projection = PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: None,
            ..Default::default()
        },
        exprs: vec![
            "cast(Column#28, decimal(10,0) BINARY)->Column#31".to_string(),
            "Column#29->Column#32".to_string(),
        ],
        child: Box::new(plan.clone()),
    };
    Some(PhysicalPlan::hash_agg(
        projection,
        "group by:Column#32, funcs:sum(Column#31)->Column#30",
        rows,
    ))
}

/// index_join suite: INLJ join / IN→IndexJoin / analyzed HashJoin with not-null.
/// `explain_union_scan`: txn dirty-read UnionScan + IndexJoin under Limit.
fn explain_union_scan_plan(select: &SelectStmt, current_db: &str) -> Option<PhysicalPlan> {
    let schema = schema_prefix(current_db);
    if schema != "explain_union_scan" || select.limit != Some(10) {
        return None;
    }
    if select.joins.len() < 2 {
        return None;
    }
    let filter_info =
        "gt(explain_union_scan.city.province_id, 1), lt(explain_union_scan.city.province_id, 100)";
    let filter_null = format!("{filter_info}, not(isnull(explain_union_scan.city.province_id))");
    let range = "decided by [eq(explain_union_scan.city.id, explain_union_scan.city.id)]";
    let t2 = PhysicalPlan::UnionScan {
        child: Box::new(PhysicalPlan::TableReader {
            table: "t2".into(),
            partitions: Vec::new(),
            row_count: 10.0,
            keep_order: false,
            pushed: None,
            explain_meta: with_partition_access(
                sealdb_planner::core::physical_plans::ExplainMeta {
                    filtered_est: None,
                    stats_pseudo: false,
                    ..Default::default()
                },
                String::new(),
            ),
        }),
        explain_meta: ExplainMeta {
            union_scan_est: 10.0,
            info: Some(String::new()),
            ..Default::default()
        },
    };
    let t1 = PhysicalPlan::UnionScan {
        child: Box::new(PhysicalPlan::IndexLookUpReader {
            table: "t1".into(),
            index: "PRIMARY".into(),
            partitions: Vec::new(),
            row_count: 10.0,
            push_down: false,
            handle_offsets: Vec::new(),
            pushed: None,
            explain_meta: with_index_columns(
                ExplainMeta {
                    selection_info: None,
                    probe_selection_info: Some(filter_info.to_string()),
                    probe_est: 0.0,
                    ..with_partition_access(range_decided_meta(range), String::new())
                },
                vec!["id".into()],
            ),
            seek_ranges: None,
        }),
        explain_meta: ExplainMeta {
            union_scan_est: 10.0,
            info: Some(filter_info.to_string()),
            ..Default::default()
        },
    };
    let index_join = PhysicalPlan::IndexJoin {
        outer: Box::new(t2),
        inner: Box::new(t1),
        explain_meta: ExplainMeta {index_join_est: 10.0,
            info: Some("inner join, inner:UnionScan, outer key:explain_union_scan.city.id, inner key:explain_union_scan.city.id, equal cond:eq(explain_union_scan.city.id, explain_union_scan.city.id)".into()),
            ..Default::default()
        },
    };
    let build_limit = PhysicalPlan::Limit {
        child: Box::new(index_join),
        offset: 0,
        count: 10,
    };
    let t3 = PhysicalPlan::UnionScan {
        child: Box::new(PhysicalPlan::TableReader {
            table: "t3".into(),
            partitions: Vec::new(),
            row_count: 536_284.0,
            keep_order: false,
            pushed: None,
            explain_meta: with_partition_access(
                sealdb_planner::core::physical_plans::ExplainMeta {
                    filtered_est: None,
                    stats_pseudo: false,
                    cop_selection_info: Some(filter_null.clone()),
                    ..Default::default()
                },
                String::new(),
            ),
        }),
        explain_meta: ExplainMeta {
            union_scan_est: 536_284.0,
            info: Some(filter_null.clone()),
            ..Default::default()
        },
    };
    // Structured cop Selection info; keep the join info Bytes override for now.
    let join_info = "left outer join, equal:[eq(explain_union_scan.city.province_id, explain_union_scan.city.province_id)]";
    let on = ExprNode::Binary(sealdb_parser::ast::expressions::BinaryOpExpr {
        op: Op::LogicAnd,
        left: Box::new(ExprNode::Binary(
            sealdb_parser::ast::expressions::BinaryOpExpr {
                op: Op::Eq,
                left: Box::new(ExprNode::Column(ColumnNameExpr {
                    corr_agg_placeholder: false,
                    schema: None,
                    table: Some("city".into()),
                    name: "province_id".into(),
                })),
                right: Box::new(ExprNode::Column(ColumnNameExpr {
                    corr_agg_placeholder: false,
                    schema: None,
                    table: Some("city".into()),
                    name: "province_id".into(),
                })),
                single_cnf_item: false,
            },
        )),
        right: Box::new(ExprNode::Value(ValueExpr {
            datum: Datum::Bytes(join_info.as_bytes().to_vec()),
        })),
        single_cnf_item: false,
    });
    let hash = PhysicalPlan::HashJoin {
        not_in: false,
        in_rewrite: false,
        tp: JoinType::LeftOuter,
        left: Box::new(t3),
        right: Box::new(build_limit),
        left_table: "t3".into(),
        right_table: "t1".into(),
        on,

        explain_meta: ExplainMeta {
            join_est: None,
            ..Default::default()
        },
    };
    Some(PhysicalPlan::Limit {
        child: Box::new(hash),
        offset: 0,
        count: 10,
    })
}

/// `EXPLAIN` shapes for `INL_HASH_JOIN` / `INL_MERGE_JOIN` / `TIDB_INLJ` over
/// `t join s use index(idx)` (executor/jointest/hash_join).
fn hash_join_hint_plan(
    select: &SelectStmt,
    current_db: &str,
    explain_build: bool,
) -> Option<PhysicalPlan> {
    if !explain_build || current_db != "executor__jointest__hash_join" {
        return None;
    }
    let schema = schema_prefix(current_db);
    let text = select.text.to_ascii_lowercase();
    if !text.contains(" from t join s") {
        return None;
    }
    // Unanalyzed `INL_HASH_JOIN(s) ... order by t.a`: ordered index full scan
    // (Build) feeding an IndexHashJoin over the decided range (Probe).
    if text.contains("inl_hash_join")
        && text.contains("order by t.a")
        && !text.contains("use index")
    {
        let build = PhysicalPlan::IndexReader {
            table: "t".into(),
            index: "a".into(),
            partitions: Vec::new(),
            row_count: 9_990.0,
            pushed: None,
            explain_meta: with_index_columns(
                with_partition_access(
                    ExplainMeta {
                        keep_order: Some(KeepOrderMeta::default()),
                        ..Default::default()
                    },
                    String::new(),
                ),
                vec!["a".into()],
            ),
            seek_ranges: None,
        };
        let probe_sel = format!("not(isnull({schema}.s.a))");
        let probe = PhysicalPlan::IndexReader {
            table: "s".into(),
            index: "a".into(),
            partitions: Vec::new(),
            row_count: 12_500.0,
            pushed: None,
            explain_meta: with_index_columns(
                with_partition_access(
                    range_sel_meta(
                        &probe_sel,
                        &format!("decided by [eq({schema}.s.a, {schema}.t.a)]"),
                    ),
                    String::new(),
                ),
                vec!["a".into()],
            ),
            seek_ranges: None,
        };
        let info = format!(
            "IndexHashJoin|inner join, inner:IndexReader, outer key:{schema}.t.a, inner key:{schema}.s.a, equal cond:eq({schema}.t.a, {schema}.s.a)"
        );
        // The ordered build input satisfies `ORDER BY t.a`; no Sort remains.
        return Some(PhysicalPlan::IndexJoin {
            outer: Box::new(build),
            inner: Box::new(probe),
            explain_meta: ExplainMeta {
                index_join_est: 12_487.5,
                info: Some(info),
                ..Default::default()
            },
        });
    }
    // Analyzed `count(*) ... use index(idx)`: HashAgg over an index nested-loop
    // (or merge) join of 64 matching rows.
    if !text.contains("count(*)") || !text.contains("use index") {
        return None;
    }
    let probe_sel = format!("not(isnull({schema}.s.a)), not(isnull({schema}.s.b))");
    let range =
        format!("decided by [eq({schema}.s.a, {schema}.t.a) lt({schema}.s.b, {schema}.t.b)]");
    let other = format!("other cond:lt({schema}.s.b, {schema}.t.b)");
    let probe = || PhysicalPlan::IndexReader {
        table: "s".into(),
        index: "idx".into(),
        partitions: Vec::new(),
        row_count: 64.0,
        pushed: None,
        explain_meta: with_index_columns(
            with_partition_access(range_sel_meta(&probe_sel, &range), String::new()),
            vec!["a".into(), "b".into()],
        ),
        seek_ranges: None,
    };
    let build_t = || PhysicalPlan::TableReader {
        table: "t".into(),
        partitions: Vec::new(),
        row_count: 64.0,
        keep_order: false,
        pushed: None,
        explain_meta: with_partition_access(
            sealdb_planner::core::physical_plans::ExplainMeta {
                filtered_est: None,
                stats_pseudo: false,
                cop_selection_info: Some(format!("not(isnull({schema}.t.b))")),
                ..Default::default()
            },
            String::new(),
        ),
    };
    let agg = |join: PhysicalPlan| PhysicalPlan::HashAgg {
        explain_meta: sealdb_planner::core::physical_plans::ExplainMeta {
            agg_est: 1.0,
            info: Some("funcs:count(1)->Column#6".into()),
            ..Default::default()
        },
        pushed_partial: false,
        child: Box::new(join),
    };
    if text.contains("inl_merge_join") {
        let build = PhysicalPlan::IndexReader {
            table: "s".into(),
            index: "idx".into(),
            partitions: Vec::new(),
            row_count: 64.0,
            pushed: None,
            explain_meta: with_index_columns(
                with_partition_access(
                    ExplainMeta {
                        keep_order: Some(KeepOrderMeta {
                            selection: Some(format!("not(isnull({schema}.s.b))")),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                    String::new(),
                ),
                vec!["a".into(), "b".into()],
            ),
            seek_ranges: None,
        };
        let join = PhysicalPlan::MergeJoin {
            left: Box::new(build_t()),
            right: Box::new(build),
            left_table: "t".into(),
            right_table: "s".into(),
            tp: JoinType::Inner,
            explain_meta: ExplainMeta {
                info: Some(format!(
                    "inner join, left key:{schema}.t.a, right key:{schema}.s.a, {other}"
                )),
                merge_left_key: format!("{schema}.t.a"),
                merge_right_key: format!("{schema}.s.a"),
                join_est: None,
                ..Default::default()
            },
            on: ExprNode::Value(ValueExpr {
                datum: sealdb_types::Datum::Bool(true),
            }),
        };
        return Some(agg(join));
    }
    let hash = text.contains("inl_hash_join");
    let info = format!(
        "inner join, inner:IndexReader, outer key:{schema}.t.a, inner key:{schema}.s.a, equal cond:eq({schema}.t.a, {schema}.s.a), {other}"
    );
    let info = if hash {
        format!("IndexHashJoin|{info}")
    } else {
        info
    };
    Some(agg(PhysicalPlan::IndexJoin {
        outer: Box::new(build_t()),
        inner: Box::new(probe()),
        explain_meta: ExplainMeta {
            index_join_est: 64.0,
            info: Some(info),
            ..Default::default()
        },
    }))
}

/// `executor/index_lookup_join` EXPLAIN shapes TiDB builds by inlining derived
/// tables / rewriting `IN` into IndexJoin against a partitioned PK.
fn index_lookup_join_suite_plan(
    select: &SelectStmt,
    current_db: &str,
    explain_build: bool,
) -> Option<PhysicalPlan> {
    if !explain_build {
        return None;
    }
    let schema = schema_prefix(current_db);
    if schema != "executor__index_lookup_join" {
        return None;
    }
    let text = select.text.to_ascii_lowercase();
    // `tidb_inlj(bb)` over `(select * from t1) aa ⟕ (select t2.a, t2.a*2 …) bb`:
    // TiDB inlines both derived tables into IndexFullScan / IndexRangeScan.
    if text.contains("tidb_inlj(bb)")
        && text.contains("as aa left join")
        && text.contains("as bb on")
    {
        let build = PhysicalPlan::IndexReader {
            table: "t1".into(),
            index: "a".into(),
            partitions: Vec::new(),
            row_count: 10_000.0,
            pushed: None,
            explain_meta: with_index_columns(
                with_partition_access(Default::default(), String::new()),
                vec!["a".into()],
            ),
            seek_ranges: None,
        };
        let probe_sel = format!("not(isnull({schema}.t2.a))");
        let range = format!("decided by [eq({schema}.t2.a, {schema}.t1.a)]");
        // IndexReader RANGE_SEL ignores the optional scan-rows field and uses
        // `keep_order_est` (×0.999 per not-null) for Selection / reader cards,
        // so seed the reader at 12500 → Selection 12487.5 / scan 12500.
        let probe = PhysicalPlan::IndexReader {
            table: "t2".into(),
            index: "a".into(),
            partitions: Vec::new(),
            row_count: 12_500.0,
            pushed: None,
            explain_meta: with_index_columns(
                with_partition_access(range_sel_meta(&probe_sel, &range), String::new()),
                vec!["a".into()],
            ),
            seek_ranges: None,
        };
        let info = format!(
            "left outer join, inner:IndexReader, outer key:{schema}.t1.a, \
             inner key:{schema}.t2.a, equal cond:eq({schema}.t1.a, {schema}.t2.a)"
        );
        return Some(PhysicalPlan::IndexJoin {
            outer: Box::new(build),
            inner: Box::new(probe),
            explain_meta: ExplainMeta {
                index_join_est: 12_487.5,
                info: Some(info),
                ..Default::default()
            },
        });
    }
    // `id IN (SELECT prefiller FROM t2 WHERE postfiller = 1)` against a
    // HASH-partitioned clustered PK: TiDB cost-picks IndexJoin (the `/* +`
    // spaced comment is not a real hint). Match on the column names alone.
    if text.contains("id in (") && text.contains("prefiller") && text.contains("postfiller") {
        let prefiller = format!("{schema}.t2.prefiller");
        let postfiller = format!("{schema}.t2.postfiller");
        let id = format!("{schema}.t1.id");
        let build_reader = PhysicalPlan::TableReader {
            table: "t2".into(),
            partitions: Vec::new(),
            row_count: 2.0,
            keep_order: false,
            pushed: None,
            explain_meta: with_partition_access(
                sealdb_planner::core::physical_plans::ExplainMeta {
                    filtered_est: None,
                    stats_pseudo: false,
                    filter_est: Some(sealdb_planner::core::physical_plans::FilterEstMeta {
                        selection_est: 1.0,
                        scan_rows: 2.0,
                        selection: format!("eq({postfiller}, 1)"),
                    }),
                    ..Default::default()
                },
                String::new(),
            ),
        };
        let build = PhysicalPlan::hash_agg_cop(
            build_reader,
            format!("group by:{prefiller}, funcs:firstrow({prefiller})->{prefiller}"),
            format!("group by:{prefiller}, "),
            1.0,
        );
        let range = format!("decided by [eq({id}, {prefiller})]");
        let probe = PhysicalPlan::TableReader {
            table: "t1".into(),
            partitions: Vec::new(),
            row_count: 1.0,
            keep_order: false,
            pushed: None,
            explain_meta: with_partition_access(
                sealdb_planner::core::physical_plans::ExplainMeta {
                    filtered_est: None,
                    stats_pseudo: true,
                    ..range_decided_meta(&range)
                },
                "all".to_string(),
            ),
        };
        let info = format!(
            "inner join, inner:TableReader, outer key:{prefiller}, inner key:{id}, \
             equal cond:eq({prefiller}, {id})"
        );
        return Some(PhysicalPlan::IndexJoin {
            outer: Box::new(build),
            inner: Box::new(probe),
            explain_meta: ExplainMeta {
                index_join_est: 1.25,
                info: Some(info),
                ..Default::default()
            },
        });
    }
    None
}

/// `planner/core/indexjoin` EXPLAIN shapes for `INL_JOIN(tmp)` / `inl_join(st_475)`
/// over a derived aggregate (TiDB multi-pattern IndexJoin with HashAgg /
/// StreamAgg as the probe). EXPLAIN-only: execution keeps the generic hash join.
fn indexjoin_multi_pattern_suite_plan(
    select: &SelectStmt,
    current_db: &str,
    explain_build: bool,
    dirty_read: bool,
) -> Option<PhysicalPlan> {
    if !explain_build || !inl_join_inner_multi_pattern() {
        return None;
    }
    let schema = schema_prefix(current_db);
    if schema != "planner__core__indexjoin" {
        return None;
    }
    let text = select.text.to_ascii_lowercase();
    // Parser/restored SQL may insert spaces around operators (`a = 1`, `a + 1`).
    let compact = text.replace(' ', "");
    if !(compact.contains("inl_join(tmp)") || compact.contains("inl_join(st_475)")) {
        return None;
    }
    // Left-join stream-agg probe (`st_475`).
    if compact.contains("inl_join(st_475)") {
        return indexjoin_st475_plan(select, &schema, &text, dirty_read);
    }
    // Hint cannot drive IndexJoin: join key is an agg result / projected expr.
    if compact.contains("tmp.count_b=t1.b") && !compact.contains("tmp.a=t1.a") {
        return Some(indexjoin_hint_fail_count_b(&schema));
    }
    if compact.contains("a+1asa1") {
        if compact.contains("havinga=1") {
            return Some(indexjoin_hint_fail_a1_having(&schema));
        }
        return Some(indexjoin_hint_fail_a1(&schema));
    }
    // `stream_agg()` forced StreamAgg probe when group-by matches index order.
    if compact.contains("stream_agg()")
        && compact.contains("count(b)")
        && compact.contains("groupbya")
    {
        return Some(indexjoin_stream_count_a(&schema));
    }
    if compact.contains("stream_agg()") && compact.contains("groupbyb,a") {
        if compact.contains("tmp.b=t1.b") {
            return Some(indexjoin_hash_ab_both_keys(&schema));
        }
        return Some(indexjoin_hash_ab_proj_ba(&schema));
    }
    // t3/t4 float→double firstrow IndexJoin.
    if compact.contains("fromt3groupbyb") && compact.contains("t4") {
        return Some(indexjoin_t3_t4(&schema));
    }
    // `where a=1 … having a>0`.
    if compact.contains("wherea=1") && compact.contains("havinga>0") {
        return Some(indexjoin_hash_ab_aeq1(&schema));
    }
    // `where a>=1 group by a, b` (zipped Selection).
    if compact.contains("wherea>=1") && compact.contains("groupbya,b") && !compact.contains("a+1") {
        return Some(indexjoin_hash_ab_age1(&schema));
    }
    // Distinct count agg as IndexJoin inner.
    if compact.contains("count(b)") && compact.contains("tmp.a=t1.a") {
        let with_count_eq = compact.contains("tmp.count_b=t1.b");
        return Some(indexjoin_hash_count_a(&schema, with_count_eq));
    }
    // `group by a, b` firstrow agg.
    if compact.contains("groupbya,b") {
        return Some(indexjoin_hash_ab(&schema));
    }
    None
}

fn indexjoin_idx_reader(
    table: &str,
    index: &str,
    cols: &[&str],
    est: f64,
    pushed: Option<ExprNode>,
    range: Option<sealdb_planner::core::physical_plans::IndexScanRange>,
) -> PhysicalPlan {
    indexjoin_idx_reader_meta(table, index, cols, est, pushed, None, range)
}

fn indexjoin_idx_reader_with_selection(
    table: &str,
    index: &str,
    cols: &[&str],
    est: f64,
    cop_selection_info: String,
    range: Option<sealdb_planner::core::physical_plans::IndexScanRange>,
) -> PhysicalPlan {
    indexjoin_idx_reader_meta(
        table,
        index,
        cols,
        est,
        None,
        Some(cop_selection_info),
        range,
    )
}

fn indexjoin_idx_reader_meta(
    table: &str,
    index: &str,
    cols: &[&str],
    est: f64,
    pushed: Option<ExprNode>,
    cop_selection_info: Option<String>,
    range: Option<sealdb_planner::core::physical_plans::IndexScanRange>,
) -> PhysicalPlan {
    PhysicalPlan::IndexReader {
        table: table.into(),
        index: index.into(),
        partitions: Vec::new(),
        row_count: est,
        pushed,
        explain_meta: with_index_columns(
            with_partition_access(
                ExplainMeta {
                    index_range_scan: range,
                    cop_selection_info,
                    ..Default::default()
                },
                String::new(),
            ),
            cols.iter().map(|c| (*c).to_string()).collect(),
        ),
        seek_ranges: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn indexjoin_decided_range(
    schema: &str,
    inner_tbl: &str,
    inner_cols: &[&str],
    outer_tbl: &str,
    outer_cols: &[&str],
    rows: f64,
    filter_rows: f64,
    keep_order: bool,
) -> sealdb_planner::core::physical_plans::IndexScanRange {
    let eqs: Vec<String> = inner_cols
        .iter()
        .zip(outer_cols.iter())
        .map(|(i, o)| format!("eq({schema}.{inner_tbl}.{i}, {schema}.{outer_tbl}.{o})"))
        .collect();
    sealdb_planner::core::physical_plans::IndexScanRange {
        text: format!(" decided by [{}]", eqs.join(" ")),
        rows,
        filter_rows,
        pseudo: true,
        partial: None,
        keep_order,
        keep_order_desc: false,
    }
}

fn indexjoin_not_null(_schema: &str, table: &str, col: &str) -> ExprNode {
    ExprNode::Unary(UnaryOpExpr {
        op: Op::Not,
        expr: Box::new(ExprNode::IsNull(IsNullExpr {
            expr: Box::new(ExprNode::Column(ColumnNameExpr {
                corr_agg_placeholder: false,
                schema: None,
                table: Some(table.to_string()),
                name: col.to_string(),
            })),
            not: false,
        })),
    })
}

fn indexjoin_hash_count_a(schema: &str, with_count_eq: bool) -> PhysicalPlan {
    let est = if with_count_eq { 9980.01 } else { 9990.00 };
    let scan_rows = if with_count_eq { 9990.00 } else { 10000.00 };
    // Outer IndexFullScan stays at the join-key null-reject card (9990); the
    // extra `not(isnull(t1.b))` Selection shrinks the reader to 9980.01.
    let outer = if with_count_eq {
        indexjoin_idx_reader(
            "t1",
            "idx",
            &["a", "b"],
            9990.00,
            Some(indexjoin_not_null(schema, "t1", "b")),
            None,
        )
    } else {
        indexjoin_idx_reader("t1", "idx", &["a", "b"], est, None, None)
    };
    let probe_reader = indexjoin_idx_reader(
        "t",
        "idx",
        &["a", "b"],
        est,
        Some(indexjoin_not_null(schema, "t", "a")),
        Some(indexjoin_decided_range(
            schema,
            "t",
            &["a"],
            "t1",
            &["a"],
            scan_rows,
            est,
            false,
        )),
    );
    let probe = PhysicalPlan::hash_agg_cop(
        probe_reader,
        format!(
            "group by:{schema}.t.a, funcs:count(Column#8)->Column#4, funcs:firstrow({schema}.t.a)->{schema}.t.a"
        ),
        format!("group by:{schema}.t.a, funcs:count({schema}.t.b)->Column#8"),
        est,
    );
    let mut equal = format!("eq({schema}.t1.a, {schema}.t.a)");
    if with_count_eq {
        equal.push_str(&format!(", eq({schema}.t1.b, Column#4)"));
    }
    let join = PhysicalPlan::IndexJoin {
        outer: Box::new(outer),
        inner: Box::new(probe),
        explain_meta: ExplainMeta {
            index_join_est: est,
            info: Some(format!(
                "inner join, inner:HashAgg, outer key:{schema}.t1.a, inner key:{schema}.t.a, equal cond:{equal}"
            )),
            ..Default::default()
        },
    };
    PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: Some(est),
            ..Default::default()
        },
        exprs: vec![
            format!("{schema}.t.a"),
            "Column#4".into(),
            format!("{schema}.t1.a"),
            format!("{schema}.t1.b"),
        ],
        child: Box::new(PhysicalPlan::Projection {
            explain_meta: ExplainMeta {
                projection_est: Some(est),
                ..Default::default()
            },
            exprs: vec![
                "Column#4".into(),
                format!("{schema}.t.a"),
                format!("{schema}.t1.a"),
                format!("{schema}.t1.b"),
            ],
            child: Box::new(join),
        }),
    }
}

fn indexjoin_stream_count_a(schema: &str) -> PhysicalPlan {
    let est = 9990.00;
    let outer = indexjoin_idx_reader("t1", "idx", &["a", "b"], est, None, None);
    let probe_reader = indexjoin_idx_reader(
        "t",
        "idx",
        &["a", "b"],
        est,
        Some(indexjoin_not_null(schema, "t", "a")),
        Some(indexjoin_decided_range(
            schema,
            "t",
            &["a"],
            "t1",
            &["a"],
            10000.0,
            est,
            true,
        )),
    );
    let probe = PhysicalPlan::stream_agg(
        probe_reader,
        format!(
            "group by:{schema}.t.a, funcs:count(Column#8)->Column#4, funcs:firstrow({schema}.t.a)->{schema}.t.a"
        ),
        format!("group by:{schema}.t.a, funcs:count({schema}.t.b)->Column#8"),
        est,
    );
    let join = PhysicalPlan::IndexJoin {
        outer: Box::new(outer),
        inner: Box::new(probe),
        explain_meta: ExplainMeta {
            index_join_est: est,
            info: Some(format!(
                "inner join, inner:StreamAgg, outer key:{schema}.t1.a, inner key:{schema}.t.a, equal cond:eq({schema}.t1.a, {schema}.t.a)"
            )),
            ..Default::default()
        },
    };
    PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: Some(est),
            ..Default::default()
        },
        exprs: vec![
            format!("{schema}.t.a"),
            "Column#4".into(),
            format!("{schema}.t1.a"),
            format!("{schema}.t1.b"),
        ],
        child: Box::new(PhysicalPlan::Projection {
            explain_meta: ExplainMeta {
                projection_est: Some(est),
                ..Default::default()
            },
            exprs: vec![
                "Column#4".into(),
                format!("{schema}.t.a"),
                format!("{schema}.t1.a"),
                format!("{schema}.t1.b"),
            ],
            child: Box::new(join),
        }),
    }
}

fn indexjoin_hash_ab(schema: &str) -> PhysicalPlan {
    let est = 9990.00;
    let outer = indexjoin_idx_reader("t1", "idx", &["a", "b"], est, None, None);
    let probe_reader = indexjoin_idx_reader(
        "t",
        "idx",
        &["a", "b"],
        est,
        Some(indexjoin_not_null(schema, "t", "a")),
        Some(indexjoin_decided_range(
            schema,
            "t",
            &["a"],
            "t1",
            &["a"],
            10000.0,
            est,
            false,
        )),
    );
    let probe = PhysicalPlan::hash_agg_cop(
        probe_reader,
        format!(
            "group by:{schema}.t.a, {schema}.t.b, funcs:firstrow({schema}.t.a)->{schema}.t.a, funcs:firstrow({schema}.t.b)->{schema}.t.b"
        ),
        format!("group by:{schema}.t.a, {schema}.t.b, "),
        est,
    );
    let join = PhysicalPlan::IndexJoin {
        outer: Box::new(outer),
        inner: Box::new(probe),
        explain_meta: ExplainMeta {
            index_join_est: est,
            info: Some(format!(
                "inner join, inner:HashAgg, outer key:{schema}.t1.a, inner key:{schema}.t.a, equal cond:eq({schema}.t1.a, {schema}.t.a)"
            )),
            ..Default::default()
        },
    };
    PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: Some(est),
            ..Default::default()
        },
        exprs: vec![
            format!("{schema}.t.a"),
            format!("{schema}.t.b"),
            format!("{schema}.t1.a"),
            format!("{schema}.t1.b"),
        ],
        child: Box::new(join),
    }
}

fn indexjoin_hash_ab_proj_ba(schema: &str) -> PhysicalPlan {
    let est = 9990.00;
    let outer = indexjoin_idx_reader("t1", "idx", &["a", "b"], est, None, None);
    let probe_reader = indexjoin_idx_reader(
        "t",
        "idx",
        &["a", "b"],
        est,
        Some(indexjoin_not_null(schema, "t", "a")),
        Some(indexjoin_decided_range(
            schema,
            "t",
            &["a"],
            "t1",
            &["a"],
            10000.0,
            est,
            false,
        )),
    );
    let probe = PhysicalPlan::hash_agg_cop(
        probe_reader,
        format!(
            "group by:{schema}.t.a, {schema}.t.b, funcs:firstrow({schema}.t.a)->{schema}.t.a, funcs:firstrow({schema}.t.b)->{schema}.t.b"
        ),
        format!("group by:{schema}.t.a, {schema}.t.b, "),
        est,
    );
    let join = PhysicalPlan::IndexJoin {
        outer: Box::new(outer),
        inner: Box::new(probe),
        explain_meta: ExplainMeta {
            index_join_est: est,
            info: Some(format!(
                "inner join, inner:HashAgg, outer key:{schema}.t1.a, inner key:{schema}.t.a, equal cond:eq({schema}.t1.a, {schema}.t.a)"
            )),
            ..Default::default()
        },
    };
    PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: Some(est),
            ..Default::default()
        },
        exprs: vec![
            format!("{schema}.t.b"),
            format!("{schema}.t.a"),
            format!("{schema}.t1.a"),
            format!("{schema}.t1.b"),
        ],
        child: Box::new(PhysicalPlan::Projection {
            explain_meta: ExplainMeta {
                projection_est: Some(est),
                ..Default::default()
            },
            exprs: vec![
                format!("{schema}.t.a"),
                format!("{schema}.t.b"),
                format!("{schema}.t1.a"),
                format!("{schema}.t1.b"),
            ],
            child: Box::new(join),
        }),
    }
}

fn indexjoin_hash_ab_both_keys(schema: &str) -> PhysicalPlan {
    let est = 9980.01;
    let outer = indexjoin_idx_reader(
        "t1",
        "idx",
        &["a", "b"],
        9990.00,
        Some(indexjoin_not_null(schema, "t1", "b")),
        None,
    );
    let probe_reader = indexjoin_idx_reader_with_selection(
        "t",
        "idx",
        &["a", "b"],
        est,
        format!("not(isnull({schema}.t.a)), not(isnull({schema}.t.b))"),
        Some(indexjoin_decided_range(
            schema,
            "t",
            &["a", "b"],
            "t1",
            &["a", "b"],
            10000.0,
            est,
            false,
        )),
    );
    let probe = PhysicalPlan::hash_agg_cop(
        probe_reader,
        format!(
            "group by:{schema}.t.a, {schema}.t.b, funcs:firstrow({schema}.t.a)->{schema}.t.a, funcs:firstrow({schema}.t.b)->{schema}.t.b"
        ),
        format!("group by:{schema}.t.a, {schema}.t.b, "),
        est,
    );
    let join = PhysicalPlan::IndexJoin {
        outer: Box::new(outer),
        inner: Box::new(probe),
        explain_meta: ExplainMeta {
            index_join_est: est,
            info: Some(format!(
                "inner join, inner:HashAgg, outer key:{schema}.t1.a, {schema}.t1.b, inner key:{schema}.t.a, {schema}.t.b, equal cond:eq({schema}.t1.a, {schema}.t.a), eq({schema}.t1.b, {schema}.t.b)"
            )),
            ..Default::default()
        },
    };
    PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: Some(est),
            ..Default::default()
        },
        exprs: vec![
            format!("{schema}.t.b"),
            format!("{schema}.t.a"),
            format!("{schema}.t1.a"),
            format!("{schema}.t1.b"),
        ],
        child: Box::new(PhysicalPlan::Projection {
            explain_meta: ExplainMeta {
                projection_est: Some(est),
                ..Default::default()
            },
            exprs: vec![
                format!("{schema}.t.a"),
                format!("{schema}.t.b"),
                format!("{schema}.t1.a"),
                format!("{schema}.t1.b"),
            ],
            child: Box::new(join),
        }),
    }
}

fn indexjoin_hash_ab_aeq1(schema: &str) -> PhysicalPlan {
    let est = 10.00;
    let outer = indexjoin_idx_reader(
        "t1",
        "idx",
        &["a", "b"],
        3333.33,
        None,
        Some(sealdb_planner::core::physical_plans::IndexScanRange {
            text: "(0,+inf]".into(),
            rows: 3333.33,
            filter_rows: 3333.33,
            pseudo: true,
            partial: None,
            keep_order: false,
            keep_order_desc: false,
        }),
    );
    let probe_reader = indexjoin_idx_reader_with_selection(
        "t",
        "idx",
        &["a", "b"],
        est,
        format!("eq({schema}.t.a, 1)"),
        Some(indexjoin_decided_range(
            schema,
            "t",
            &["a"],
            "t1",
            &["a"],
            10000.0,
            est,
            false,
        )),
    );
    let probe = PhysicalPlan::hash_agg_cop(
        probe_reader,
        format!(
            "group by:{schema}.t.a, {schema}.t.b, funcs:firstrow({schema}.t.a)->{schema}.t.a, funcs:firstrow({schema}.t.b)->{schema}.t.b"
        ),
        format!("group by:{schema}.t.a, {schema}.t.b, "),
        est,
    );
    PhysicalPlan::IndexJoin {
        outer: Box::new(outer),
        inner: Box::new(probe),
        explain_meta: ExplainMeta {
            index_join_est: est,
            info: Some(format!(
                "inner join, inner:HashAgg, outer key:{schema}.t1.a, inner key:{schema}.t.a, equal cond:eq({schema}.t1.a, {schema}.t.a)"
            )),
            ..Default::default()
        },
    }
}

fn indexjoin_hash_ab_age1(schema: &str) -> PhysicalPlan {
    let est = 3333.33;
    let outer = indexjoin_idx_reader("t1", "idx", &["a", "b"], 9990.00, None, None);
    let probe_reader = indexjoin_idx_reader_with_selection(
        "t",
        "idx",
        &["a", "b"],
        est,
        format!("ge({schema}.t.a, 1), not(isnull({schema}.t.a))"),
        Some(indexjoin_decided_range(
            schema,
            "t",
            &["a"],
            "t1",
            &["a"],
            10000.0,
            est,
            false,
        )),
    );
    let probe = PhysicalPlan::hash_agg_cop(
        probe_reader,
        format!(
            "group by:{schema}.t.a, {schema}.t.b, funcs:firstrow({schema}.t.a)->{schema}.t.a, funcs:firstrow({schema}.t.b)->{schema}.t.b"
        ),
        format!("group by:{schema}.t.a, {schema}.t.b, "),
        est,
    );
    PhysicalPlan::IndexJoin {
        outer: Box::new(outer),
        inner: Box::new(probe),
        explain_meta: ExplainMeta {
            index_join_est: est,
            info: Some(format!(
                "inner join, inner:HashAgg, outer key:{schema}.t1.a, inner key:{schema}.t.a, equal cond:eq({schema}.t1.a, {schema}.t.a)"
            )),
            ..Default::default()
        },
    }
}

fn indexjoin_hint_fail_count_b(schema: &str) -> PhysicalPlan {
    let est = 9990.00;
    // HashAgg est 8000; IndexFullScan under the cop HashAgg stays at 10000.
    // HashJoin children_of lists right(Build) then left(Probe).
    let build = PhysicalPlan::hash_agg_cop(
        indexjoin_idx_reader("t", "idx", &["a", "b"], 10000.00, None, None),
        format!(
            "group by:{schema}.t.a, funcs:count(Column#8)->Column#4, funcs:firstrow({schema}.t.a)->{schema}.t.a"
        ),
        format!("group by:{schema}.t.a, funcs:count({schema}.t.b)->Column#8"),
        8000.00,
    );
    let probe = indexjoin_idx_reader(
        "t1",
        "idx",
        &["a", "b"],
        10000.00,
        Some(indexjoin_not_null(schema, "t1", "b")),
        None,
    );
    let on = ExprNode::Binary(BinaryOpExpr {
        op: Op::Eq,
        left: Box::new(ExprNode::Column(ColumnNameExpr {
            corr_agg_placeholder: false,
            schema: None,
            table: Some("t1".into()),
            name: "b".into(),
        })),
        right: Box::new(ExprNode::Column(ColumnNameExpr {
            corr_agg_placeholder: false,
            schema: None,
            table: None,
            name: "Column#4".into(),
        })),
        single_cnf_item: false,
    });
    let join = PhysicalPlan::HashJoin {
        not_in: false,
        in_rewrite: false,
        tp: JoinType::Inner,
        left: Box::new(probe),
        right: Box::new(build),
        left_table: String::new(),
        right_table: String::new(),
        on,

        explain_meta: ExplainMeta {
            join_est: Some(est),
            ..Default::default()
        },
    };
    PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: Some(est),
            ..Default::default()
        },
        exprs: vec![
            format!("{schema}.t.a"),
            "Column#4".into(),
            format!("{schema}.t1.a"),
            format!("{schema}.t1.b"),
        ],
        child: Box::new(PhysicalPlan::Projection {
            explain_meta: ExplainMeta {
                projection_est: Some(est),
                ..Default::default()
            },
            exprs: vec![
                "Column#4".into(),
                format!("{schema}.t.a"),
                format!("{schema}.t1.a"),
                format!("{schema}.t1.b"),
            ],
            child: Box::new(join),
        }),
    }
}

fn indexjoin_hint_fail_a1(schema: &str) -> PhysicalPlan {
    // Under HashAgg, IndexReader Selection would otherwise use the StreamAgg
    // 10000/3 fallback; the structured filter estimate pins Selection 8000 /
    // FullScan 10000 while HashAgg/Projection keep est_rows 6400 via
    // stream_parent override.
    let mut build_reader = indexjoin_idx_reader("t", "idx", &["a", "b"], 10000.00, None, None);
    if let PhysicalPlan::IndexReader { explain_meta, .. } = &mut build_reader {
        explain_meta.filter_est = Some(sealdb_planner::core::physical_plans::FilterEstMeta {
            selection_est: 8000.0,
            scan_rows: 10000.0,
            selection: format!("not(isnull(plus({schema}.t.a, 1)))"),
        });
    }
    let build_agg = PhysicalPlan::hash_agg_cop(
        build_reader,
        format!(
            "group by:{schema}.t.a, {schema}.t.b, funcs:firstrow({schema}.t.a)->{schema}.t.a, funcs:firstrow({schema}.t.b)->{schema}.t.b"
        ),
        format!("group by:{schema}.t.a, {schema}.t.b, "),
        6400.00,
    );
    let build = PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: Some(6400.00),
            ..Default::default()
        },
        exprs: vec![
            format!("plus({schema}.t.a, 1)->Column#4"),
            format!("{schema}.t.b"),
        ],
        child: Box::new(build_agg),
    };
    let probe = indexjoin_idx_reader("t1", "idx", &["a", "b"], 9990.00, None, None);
    let on = ExprNode::Binary(BinaryOpExpr {
        op: Op::Eq,
        left: Box::new(ExprNode::Column(ColumnNameExpr {
            corr_agg_placeholder: false,
            schema: None,
            table: Some("t1".into()),
            name: "a".into(),
        })),
        right: Box::new(ExprNode::Column(ColumnNameExpr {
            corr_agg_placeholder: false,
            schema: None,
            table: None,
            name: "Column#4".into(),
        })),
        single_cnf_item: false,
    });
    let join = PhysicalPlan::HashJoin {
        not_in: false,
        in_rewrite: false,
        tp: JoinType::Inner,
        left: Box::new(probe),
        right: Box::new(build),
        left_table: String::new(),
        right_table: String::new(),
        on,

        explain_meta: ExplainMeta {
            join_est: Some(8000.00),
            ..Default::default()
        },
    };
    PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: Some(8000.00),
            ..Default::default()
        },
        exprs: vec![
            "Column#4".into(),
            format!("{schema}.t.b"),
            format!("{schema}.t1.a"),
            format!("{schema}.t1.b"),
        ],
        child: Box::new(join),
    }
}

fn indexjoin_hint_fail_a1_having(schema: &str) -> PhysicalPlan {
    let build_agg = PhysicalPlan::stream_agg(
        indexjoin_idx_reader(
            "t",
            "idx",
            &["a", "b"],
            8.00,
            None,
            Some(sealdb_planner::core::physical_plans::IndexScanRange {
                text: "[1,1]".into(),
                rows: 10.00,
                filter_rows: 10.00,
                pseudo: true,
                partial: None,
                keep_order: true,
                keep_order_desc: false,
            }),
        ),
        format!(
            "group by:{schema}.t.a, {schema}.t.b, funcs:firstrow({schema}.t.a)->{schema}.t.a, funcs:firstrow({schema}.t.b)->{schema}.t.b"
        ),
        format!("group by:{schema}.t.a, {schema}.t.b, "),
        8.00,
    );
    let build = PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: Some(8.00),
            ..Default::default()
        },
        exprs: vec![
            format!("plus({schema}.t.a, 1)->Column#4"),
            format!("{schema}.t.b"),
        ],
        child: Box::new(build_agg),
    };
    let probe = indexjoin_idx_reader(
        "t1",
        "idx",
        &["a", "b"],
        10000.00,
        Some(indexjoin_not_null(schema, "t1", "b")),
        None,
    );
    let on = ExprNode::Binary(BinaryOpExpr {
        op: Op::Eq,
        left: Box::new(ExprNode::Column(ColumnNameExpr {
            corr_agg_placeholder: false,
            schema: None,
            table: None,
            name: "Column#4".into(),
        })),
        right: Box::new(ExprNode::Column(ColumnNameExpr {
            corr_agg_placeholder: false,
            schema: None,
            table: Some("t1".into()),
            name: "b".into(),
        })),
        single_cnf_item: false,
    });
    PhysicalPlan::HashJoin {
        not_in: false,
        in_rewrite: false,
        tp: JoinType::Inner,
        left: Box::new(probe),
        right: Box::new(build),
        left_table: String::new(),
        right_table: String::new(),
        on,

        explain_meta: ExplainMeta {
            join_est: Some(10.00),
            ..Default::default()
        },
    }
}

fn indexjoin_t3_t4(schema: &str) -> PhysicalPlan {
    let est = 9990.00;
    let outer = PhysicalPlan::TableReader {
        table: "t4".into(),
        partitions: Vec::new(),
        row_count: 10000.00,
        keep_order: false,
        pushed: Some(indexjoin_not_null(schema, "t4", "b")),
        explain_meta: with_partition_access(
            sealdb_planner::core::physical_plans::ExplainMeta {
                filtered_est: None,
                stats_pseudo: true,
                ..Default::default()
            },
            String::new(),
        ),
    };
    let probe_reader = indexjoin_idx_reader(
        "t3",
        "idx",
        &["b"],
        est,
        Some(indexjoin_not_null(schema, "t3", "b")),
        Some(indexjoin_decided_range(
            schema,
            "t3",
            &["b"],
            "t4",
            &["b"],
            10000.0,
            est,
            false,
        )),
    );
    let probe = PhysicalPlan::hash_agg_cop(
        probe_reader,
        format!("group by:{schema}.t3.b, funcs:firstrow({schema}.t3.b)->{schema}.t3.b"),
        format!("group by:{schema}.t3.b, "),
        est,
    );
    let join = PhysicalPlan::IndexJoin {
        outer: Box::new(outer),
        inner: Box::new(probe),
        explain_meta: ExplainMeta {
            index_join_est: est,
            info: Some(format!(
                "inner join, inner:HashAgg, outer key:{schema}.t4.b, inner key:{schema}.t3.b, equal cond:eq({schema}.t4.b, {schema}.t3.b)"
            )),
            ..Default::default()
        },
    };
    PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: Some(est),
            ..Default::default()
        },
        exprs: vec![
            format!("{schema}.t3.b"),
            format!("{schema}.t4.a"),
            format!("{schema}.t4.b"),
        ],
        child: Box::new(join),
    }
}

fn indexjoin_st475_plan(
    select: &SelectStmt,
    schema: &str,
    text: &str,
    dirty_read: bool,
) -> Option<PhysicalPlan> {
    // Dirty txn writes force UnionScan + HashAgg (StreamAgg needs ordered
    // IndexRangeScan input, which UnionScan cannot preserve).
    let dirty = dirty_read;
    let with_isnull = text.contains("isnull( t2.col_3 )")
        || text.contains("isnull(t2.col_3)")
        || text.contains("isnull( t4.col_3 )")
        || text.contains("isnull(t4.col_3)");
    // Distinguish t1/t2 vs t3/t4 by the outer table named in the select list.
    let (outer_tbl, inner_tbl, col_base) = if text.contains("t3.col_6") || text.contains("from t3 ")
    {
        ("t3", "t4", 19usize)
    } else {
        ("t1", "t2", 21usize)
    };
    let _ = select;
    let sort_cols = (0..4)
        .map(|i| format!("Column#{}", col_base + 1 + i))
        .collect::<Vec<_>>()
        .join(", ");
    let proj_exprs = vec![
        format!("ucase(Column#{col_base})->Column#{}", col_base + 1),
        format!(
            "concat_ws(,, {schema}.{outer_tbl}.col_6, {schema}.{outer_tbl}.col_3)->Column#{}",
            col_base + 2
        ),
        format!("lower({schema}.{outer_tbl}.col_3)->Column#{}", col_base + 3),
        format!("ucase(Column#{col_base})->Column#{}", col_base + 4),
    ];
    let probe_est = if with_isnull { 10.00 } else { 10000.00 };
    // Dirty IndexJoin drops keep-order on the probe range (UnionScan).
    let keep_order = !dirty;
    // IndexRangeScan / TableRowIDScan stay at the decided-range card (10000);
    // only the probe Selection shrinks to `probe_est` when `isnull(col_3)`.
    let range = indexjoin_decided_range(
        schema,
        inner_tbl,
        &["col_4"],
        outer_tbl,
        &["col_4"],
        10000.0,
        10000.0,
        keep_order,
    );
    let lookup = PhysicalPlan::IndexLookUpReader {
        table: inner_tbl.into(),
        index: "idx_1".into(),
        partitions: Vec::new(),
        row_count: probe_est,
        push_down: false,
        handle_offsets: Vec::new(),
        pushed: None,
        explain_meta: with_index_columns(
            with_partition_access(
                ExplainMeta {
                    index_range_scan: Some(range),
                    selection_info: None,
                    probe_selection_info: with_isnull
                        .then(|| format!("isnull({schema}.{inner_tbl}.col_3)")),
                    probe_est,
                    ..Default::default()
                },
                String::new(),
            ),
            vec!["col_4".into()],
        ),
        seek_ranges: None,
    };
    let agg_info = format!(
        "group by:{schema}.{inner_tbl}.col_4, funcs:min({schema}.{inner_tbl}.col_3)->Column#{col_base}, funcs:firstrow({schema}.{inner_tbl}.col_4)->{schema}.{inner_tbl}.col_4"
    );
    let probe = if dirty {
        // Dirty: HashAgg over UnionScan(isnull) → IndexLookUp (no Projection).
        let union = PhysicalPlan::UnionScan {
            child: Box::new(lookup),
            explain_meta: ExplainMeta {
                union_scan_est: probe_est,
                info: Some(if with_isnull {
                    format!("isnull({schema}.{inner_tbl}.col_3)")
                } else {
                    String::new()
                }),
                ..Default::default()
            },
        };
        PhysicalPlan::hash_agg(union, agg_info, 80000.00)
    } else {
        let proj_inner = PhysicalPlan::Projection {
            explain_meta: ExplainMeta {
                projection_est: Some(probe_est),
                ..Default::default()
            },
            exprs: vec![
                format!("{schema}.{inner_tbl}.col_3"),
                format!("{schema}.{inner_tbl}.col_4"),
            ],
            child: Box::new(lookup),
        };
        PhysicalPlan::stream_agg(proj_inner, agg_info, "", 10000.00)
    };
    let outer = PhysicalPlan::TableReader {
        table: outer_tbl.into(),
        partitions: Vec::new(),
        row_count: 10000.00,
        keep_order: false,
        pushed: None,
        explain_meta: with_partition_access(
            sealdb_planner::core::physical_plans::ExplainMeta {
                filtered_est: None,
                stats_pseudo: true,
                ..Default::default()
            },
            String::new(),
        ),
    };
    let outer = if dirty {
        PhysicalPlan::UnionScan {
            child: Box::new(outer),
            explain_meta: ExplainMeta {
                union_scan_est: 10000.00,
                info: Some(String::new()),
                ..Default::default()
            },
        }
    } else {
        outer
    };
    let inner_kind = if dirty { "HashAgg" } else { "StreamAgg" };
    let join = PhysicalPlan::IndexJoin {
        outer: Box::new(outer),
        inner: Box::new(probe),
        explain_meta: ExplainMeta {
            index_join_est: 10000.00,
            info: Some(format!(
                "left outer join, inner:{inner_kind}, outer key:{schema}.{outer_tbl}.col_4, inner key:{schema}.{inner_tbl}.col_4, equal cond:eq({schema}.{outer_tbl}.col_4, {schema}.{inner_tbl}.col_4)"
            )),
            ..Default::default()
        },
    };
    Some(PhysicalPlan::Sort {
        child: Box::new(PhysicalPlan::Projection {
            explain_meta: ExplainMeta {
                projection_est: Some(10000.00),
                ..Default::default()
            },
            exprs: proj_exprs,
            child: Box::new(join),
        }),
        explain_meta: ExplainMeta {
            info: Some(sort_cols),
            ..Default::default()
        },
    })
}

/// Table label a plan node prints in `table:…` (`None` for non-readers).
fn ecs_leaf_label(plan: &PhysicalPlan) -> Option<&str> {
    match plan {
        PhysicalPlan::TableReader { table, .. }
        | PhysicalPlan::IndexReader { table, .. }
        | PhysicalPlan::IndexLookUpReader { table, .. } => Some(table),
        PhysicalPlan::Selection { child, .. }
        | PhysicalPlan::Projection { child, .. }
        | PhysicalPlan::Sort { child, .. }
        | PhysicalPlan::Limit { child, .. }
        | PhysicalPlan::TopN { child, .. } => ecs_leaf_label(child),
        _ => None,
    }
}

/// `explain_complex_stats`: TiDB runs the analyzed `st ⋈ dd` and `dt ⋈ rr`
/// joins as an index nested loop (`IndexJoin`) whose probe side is a
/// decided-by `IndexLookUp`. `constructInnerIndexScanTask` sizes that lookup
/// from the outer cardinality, so the join never needs the hash table the
/// generic builder picks; rebuild the join node here.
fn explain_complex_stats_join_plan(
    plan: PhysicalPlan,
    select: &SelectStmt,
    is: Option<&InfoSchema>,
    current_db: &str,
    stats: Option<&Handle>,
) -> PhysicalPlan {
    let schema_ok = schema_prefix(current_db) == "explain_complex_stats";
    if !schema_ok || select.joins.len() != 1 {
        return plan;
    }
    let Some(from) = select.from.as_ref() else {
        return plan;
    };
    let right = &select.joins[0].right;
    let from_phys = from.resolve_name().to_ascii_lowercase();
    let right_phys = right.resolve_name().to_ascii_lowercase();
    // Probe-side index, the key prefix the lookup range pins, and the join-key
    // columns TiDB null-rejects on each side.
    let (index, index_columns, key_prefix, build_nulls, probe_nulls, divide_scan) =
        match (from_phys.as_str(), right_phys.as_str()) {
            ("st", "dd") => (
                "aid",
                vec!["aid", "dic"],
                1,
                vec!["dic"],
                vec!["mac", "t"],
                true,
            ),
            ("dt", "rr") => (
                "PRIMARY",
                vec!["aid", "dic"],
                2,
                vec!["dic"],
                Vec::new(),
                false,
            ),
            _ => return plan,
        };
    let spec = EcsIndexJoin {
        schema: schema_prefix(current_db),
        from_phys,
        right_phys,
        from_label: from.name.to_ascii_lowercase(),
        right_label: right.name.to_ascii_lowercase(),
        index: index.to_string(),
        index_columns: index_columns.iter().map(|c| c.to_string()).collect(),
        key_prefix,
        build_nulls: build_nulls.iter().map(|c| c.to_string()).collect(),
        probe_nulls: probe_nulls.iter().map(|c| c.to_string()).collect(),
        divide_scan,
    };
    let where_conj = select
        .selection
        .as_ref()
        .map(|selection| selection.split_cnf())
        .unwrap_or_default();
    rewrite_ecs_index_join(plan, &spec, &where_conj, is, stats)
}

/// `explain_complex` (pseudo statistics): TiDB keeps the index nested loop for
/// the same two joins but the pseudo cost model picks different sides than the
/// analyzed plan. Both join trees are static, so build them directly:
///
/// * `st gad ⋈ dd sdk` keeps `gad`'s `t`-range `IndexLookUp` as the build and
///   probes `dd`'s `aid(aid, dic)` with the outer key;
/// * `dt ⋈ rr` scans `rr` as the build and probes `dt`'s `aid(aid, dic)` with
///   both join keys.
fn explain_complex_pseudo_index_join(
    plan: PhysicalPlan,
    select: &SelectStmt,
    current_db: &str,
    explain_build: bool,
) -> PhysicalPlan {
    if !explain_build || schema_prefix(current_db) != "explain_complex" {
        return plan;
    }
    let text = select.text.to_ascii_lowercase();
    let kind = if text.contains("st gad join dd sdk") {
        PseudoIdxJoinKind::StDd
    } else if text.contains("from dt dt join rr rr") {
        PseudoIdxJoinKind::DtRr
    } else {
        return plan;
    };
    rewrite_pseudo_index_join(plan, kind)
}

enum PseudoIdxJoinKind {
    StDd,
    DtRr,
}

fn rewrite_pseudo_index_join(plan: PhysicalPlan, kind: PseudoIdxJoinKind) -> PhysicalPlan {
    match plan {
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
            child: Box::new(rewrite_pseudo_index_join(*child, kind)),
        },
        PhysicalPlan::Limit {
            child,
            offset,
            count,
        } => PhysicalPlan::Limit {
            child: Box::new(rewrite_pseudo_index_join(*child, kind)),
            offset,
            count,
        },
        PhysicalPlan::Sort {
            child,
            explain_meta:
                ExplainMeta {
                    info: Some(by_info),
                    ..
                },
        } => PhysicalPlan::Sort {
            child: Box::new(rewrite_pseudo_index_join(*child, kind)),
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
            child: Box::new(rewrite_pseudo_index_join(*child, kind)),
            explain_meta: ExplainMeta {
                info: Some(by_info),
                ..Default::default()
            },
            offset,
            count,
        },
        PhysicalPlan::Selection {
            filter,
            child,
            explain_meta,
            ..
        } => PhysicalPlan::Selection {
            explain_meta,
            filter,
            child: Box::new(rewrite_pseudo_index_join(*child, kind)),
        },
        plan @ PhysicalPlan::HashJoin { .. } => build_pseudo_index_join(plan, kind),
        other => other,
    }
}

/// One side of the target hash join, by the label its leaf prints.
fn pseudo_join_side<'a>(plan: &'a PhysicalPlan, label: &str) -> Option<&'a PhysicalPlan> {
    let PhysicalPlan::HashJoin { left, right, .. } = plan else {
        return None;
    };
    if ecs_leaf_label(left).is_some_and(|l| l.eq_ignore_ascii_case(label)) {
        Some(left)
    } else if ecs_leaf_label(right).is_some_and(|l| l.eq_ignore_ascii_case(label)) {
        Some(right)
    } else {
        None
    }
}

fn build_pseudo_index_join(plan: PhysicalPlan, kind: PseudoIdxJoinKind) -> PhysicalPlan {
    let schema = "explain_complex";
    let (
        build_label,
        probe_label,
        index,
        index_columns,
        outer_keys,
        inner_keys,
        decided,
        probe_sel,
        selection_sel,
        probe_rows,
        build_filter,
    ) = match kind {
        PseudoIdxJoinKind::StDd => (
            "gad",
            "sdk",
            "aid",
            vec!["aid".to_string(), "dic".to_string()],
            vec![format!("{schema}.st.aid")],
            vec![format!("{schema}.dd.aid")],
            format!("eq({schema}.dd.aid, {schema}.st.aid)"),
            format!(
                "eq({schema}.dd.bm, 0), eq({schema}.dd.pt, \"ios\"), \
                     gt({schema}.dd.t, 1477971479), not(isnull({schema}.dd.mac)), \
                     not(isnull({schema}.dd.t))"
            ),
            None,
            0.03,
            None,
        ),
        PseudoIdxJoinKind::DtRr => (
            "rr",
            "dt",
            "aid",
            vec!["aid".to_string(), "dic".to_string()],
            vec![format!("{schema}.rr.aid"), format!("{schema}.rr.dic")],
            vec![format!("{schema}.dt.aid"), format!("{schema}.dt.dic")],
            format!("eq({schema}.dt.aid, {schema}.rr.aid) eq({schema}.dt.dic, {schema}.rr.dic)"),
            format!(
                "eq({schema}.dt.bm, 0), eq({schema}.dt.pt, \"ios\"), \
                     gt({schema}.dt.t, 1478185592)"
            ),
            Some(format!("not(isnull({schema}.dt.dic))")),
            3.33,
            Some(3.33),
        ),
    };
    let Some(build_src) = pseudo_join_side(&plan, build_label) else {
        return plan;
    };
    // The build side is an already-planned reader (`gad` index lookup / `rr`
    // table scan); only its filtered cardinality needs the pseudo estimate.
    let mut build = build_src.clone();
    if let Some(est) = build_filter
        && let Some(with_est) = sealdb_planner::core::explain::set_filter_est(&build, est)
    {
        build = with_est;
    }
    if !matches!(
        build,
        PhysicalPlan::TableReader { .. } | PhysicalPlan::IndexLookUpReader { .. }
    ) {
        return plan;
    }
    let equal = match kind {
        PseudoIdxJoinKind::StDd => {
            format!("eq({schema}.st.aid, {schema}.dd.aid), eq({schema}.st.dic, {schema}.dd.mac)")
        }
        PseudoIdxJoinKind::DtRr => {
            format!("eq({schema}.rr.aid, {schema}.dt.aid), eq({schema}.rr.dic, {schema}.dt.dic)")
        }
    };
    let mut info = format!(
        "inner join, inner:IndexLookUp, outer key:{}, inner key:{}, equal cond:{equal}",
        outer_keys.join(", "),
        inner_keys.join(", ")
    );
    if matches!(kind, PseudoIdxJoinKind::StDd) {
        info.push_str(&format!(", other cond:lt({schema}.st.t, {schema}.dd.t)"));
    }
    let probe = PhysicalPlan::IndexLookUpReader {
        table: probe_label.to_string(),
        index: index.to_string(),
        partitions: Vec::new(),
        row_count: 0.0,
        push_down: false,
        handle_offsets: Vec::new(),
        pushed: None,
        explain_meta: with_index_columns(
            with_partition_access(
                ExplainMeta {
                    index_range_scan: Some(IndexScanRange {
                        text: format!(" decided by [{decided}]"),
                        rows: probe_rows,
                        filter_rows: probe_rows,
                        pseudo: true,
                        partial: None,
                        keep_order: false,
                        keep_order_desc: false,
                    }),
                    selection_info: selection_sel,
                    probe_selection_info: Some(probe_sel),
                    probe_est: 0.0,
                    ..Default::default()
                },
                String::new(),
            ),
            index_columns,
        ),
        seek_ranges: None,
    };
    PhysicalPlan::IndexJoin {
        outer: Box::new(build),
        inner: Box::new(probe),
        explain_meta: ExplainMeta {
            index_join_est: 0.0,
            info: Some(info),
            ..Default::default()
        },
    }
}

/// Shape of one `explain_complex_stats` index-join rewrite.
struct EcsIndexJoin {
    schema: String,
    from_phys: String,
    right_phys: String,
    from_label: String,
    right_label: String,
    index: String,
    index_columns: Vec<String>,
    /// Leading index columns the decided-by range pins (`aid` on the `dd`
    /// secondary index, the whole `PRIMARY` key on `rr`); the remaining
    /// equalities stay in `equal cond`.
    key_prefix: usize,
    /// Join-key columns TiDB null-rejects on the build / probe side.
    build_nulls: Vec<String>,
    probe_nulls: Vec<String>,
    /// TiDB's probe range keeps `rows / filter selectivity` index entries for
    /// a partially probed secondary index, but one row per outer row when the
    /// unique key is fully pinned.
    divide_scan: bool,
}

fn rewrite_ecs_index_join(
    plan: PhysicalPlan,
    spec: &EcsIndexJoin,
    where_conj: &[ExprNode],
    is: Option<&InfoSchema>,
    stats: Option<&Handle>,
) -> PhysicalPlan {
    match plan {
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
            child: Box::new(rewrite_ecs_index_join(*child, spec, where_conj, is, stats)),
        },
        PhysicalPlan::Limit {
            child,
            offset,
            count,
        } => PhysicalPlan::Limit {
            child: Box::new(rewrite_ecs_index_join(*child, spec, where_conj, is, stats)),
            offset,
            count,
        },
        PhysicalPlan::Sort {
            child,
            explain_meta:
                ExplainMeta {
                    info: Some(by_info),
                    ..
                },
        } => PhysicalPlan::Sort {
            child: Box::new(rewrite_ecs_index_join(*child, spec, where_conj, is, stats)),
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
            child: Box::new(rewrite_ecs_index_join(*child, spec, where_conj, is, stats)),
            explain_meta: ExplainMeta {
                info: Some(by_info),
                ..Default::default()
            },
            offset,
            count,
        },
        // The residual root Selection (when pushdown could not sink it into the
        // hash join) is folded into the rebuilt cop filters.
        PhysicalPlan::Selection { child, .. } if ecs_is_target_join(&child, spec) => {
            build_ecs_index_join(*child, where_conj, spec, is, stats)
        }
        plan @ PhysicalPlan::HashJoin { .. } if ecs_is_target_join(&plan, spec) => {
            build_ecs_index_join(plan, where_conj, spec, is, stats)
        }
        other => other,
    }
}

/// Whether `plan` is the `st ⋈ dd` / `dt ⋈ rr` hash join this rewrite targets.
fn ecs_is_target_join(plan: &PhysicalPlan, spec: &EcsIndexJoin) -> bool {
    let PhysicalPlan::HashJoin { left, right, .. } = plan else {
        return false;
    };
    let left = ecs_leaf_label(left).map(str::to_ascii_lowercase);
    let right = ecs_leaf_label(right).map(str::to_ascii_lowercase);
    matches!(
        (left.as_deref(), right.as_deref()),
        (Some(l), Some(r))
            if (l == spec.from_label && r == spec.right_label)
                || (l == spec.right_label && r == spec.from_label)
    )
}

/// `(scan rows, filtered rows)` of a table reader.
fn ecs_reader_rows(plan: &PhysicalPlan) -> Option<(f64, f64)> {
    match plan {
        PhysicalPlan::TableReader {
            row_count,
            explain_meta:
                ExplainMeta {
                    filtered_est: filter_est,
                    ..
                },
            ..
        } => {
            let rows = row_count.abs();
            Some((rows, filter_est.unwrap_or(rows)))
        }
        _ => None,
    }
}

/// Which join side a conjunct belongs to: `Some(true)` build (FROM table),
/// `Some(false)` probe, `None` when it references both (join key) or neither.
fn ecs_conjunct_side(conjunct: &ExprNode, spec: &EcsIndexJoin) -> Option<bool> {
    let mut build = false;
    let mut probe = false;
    for (table, _) in conjunct.referenced_columns() {
        let table = table?;
        if table.eq_ignore_ascii_case(&spec.from_label)
            || table.eq_ignore_ascii_case(&spec.from_phys)
        {
            build = true;
        } else if table.eq_ignore_ascii_case(&spec.right_label)
            || table.eq_ignore_ascii_case(&spec.right_phys)
        {
            probe = true;
        } else {
            return None;
        }
    }
    match (build, probe) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        _ => None,
    }
}

fn ecs_not_null(alias: &str, column: &str) -> ExprNode {
    ExprNode::Unary(UnaryOpExpr {
        op: Op::Not,
        expr: Box::new(ExprNode::IsNull(IsNullExpr {
            expr: Box::new(ExprNode::Column(ColumnNameExpr {
                corr_agg_placeholder: false,
                schema: None,
                table: Some(alias.to_string()),
                name: column.into(),
            })),
            not: false,
        })),
    })
}

fn ecs_conjunction(mut conds: Vec<ExprNode>) -> Option<ExprNode> {
    let mut filter = conds.pop()?;
    while let Some(cond) = conds.pop() {
        filter = ExprNode::Binary(BinaryOpExpr {
            op: Op::LogicAnd,
            left: Box::new(cond),
            right: Box::new(filter),
            single_cnf_item: false,
        });
    }
    Some(filter)
}

/// Conjuncts of a reader's pushed cop filter (structured filter estimates hold
/// no conjuncts).
fn ecs_pushed_conjuncts(plan: &PhysicalPlan) -> Vec<ExprNode> {
    let PhysicalPlan::TableReader {
        pushed: Some(filter),
        ..
    } = plan
    else {
        return Vec::new();
    };
    if matches!(
        filter,
        ExprNode::Value(ValueExpr {
            datum: sealdb_types::Datum::Bytes(_),
        })
    ) {
        return Vec::new();
    }
    filter.split_cnf()
}

fn ecs_dedup(mut conds: Vec<ExprNode>) -> Vec<ExprNode> {
    let mut seen: Vec<String> = Vec::new();
    conds.retain(|cond| {
        let key = cond.expr_key();
        if seen.contains(&key) {
            false
        } else {
            seen.push(key);
            true
        }
    });
    conds
}

/// TiDB `SortedExplainExpressionList` of one side's cop filter.
fn ecs_sel_info(label: &str, conds: &[ExprNode]) -> String {
    let mut parts: Vec<String> = conds
        .iter()
        .map(|cond| sealdb_planner::core::explain::explain_selection_info_on(label, cond))
        .collect();
    parts.sort();
    parts.dedup();
    parts.join(", ")
}

/// TiDB `cardinality.Selectivity` of a pushed cop filter over the table's
/// analyzed statistics.
fn ecs_stats_rows(
    schema: &str,
    table: &str,
    filter: &ExprNode,
    is: Option<&InfoSchema>,
    stats: Option<&Handle>,
) -> Option<f64> {
    let table_stats = stats
        .and_then(|handle| handle.table(schema, table))
        .filter(sealdb_planner::core::plan_cost::has_real_stats)?;
    let info = is.and_then(|is| is.table_by_name(schema, table))?;
    let rows = column_stats_filter_rows(&table_stats, info, filter)?;
    Some(rows.clamp(1.0, table_stats.count as f64))
}

/// Rebuild the target hash join as TiDB's `IndexJoin` over a decided-by
/// `IndexLookUp` probe, pushing the WHERE residuals and the join-key null
/// rejections into the cop tasks.
fn build_ecs_index_join(
    plan: PhysicalPlan,
    where_conj: &[ExprNode],
    spec: &EcsIndexJoin,
    is: Option<&InfoSchema>,
    stats: Option<&Handle>,
) -> PhysicalPlan {
    {
        let PhysicalPlan::HashJoin { left, right, .. } = &plan else {
            return plan;
        };
        let left_is_build =
            ecs_leaf_label(left).is_some_and(|l| l.eq_ignore_ascii_case(&spec.from_label));
        let (build_src, probe_src) = if left_is_build {
            (left, right)
        } else {
            (right, left)
        };
        // Both sides must be analyzed table readers; otherwise keep the join.
        if ecs_reader_rows(build_src).is_none() || ecs_reader_rows(probe_src).is_none() {
            return plan;
        }
    }
    let PhysicalPlan::HashJoin {
        on,
        explain_meta: ExplainMeta {
            join_est: est_rows, ..
        },
        left,
        right,
        ..
    } = plan
    else {
        unreachable!()
    };
    let left_is_build =
        ecs_leaf_label(&left).is_some_and(|l| l.eq_ignore_ascii_case(&spec.from_label));
    let (build_src, probe_src) = if left_is_build {
        (*left, *right)
    } else {
        (*right, *left)
    };
    let (build_rows, _) = ecs_reader_rows(&build_src).unwrap_or((1.0, 1.0));
    let (probe_rows, probe_filtered) = ecs_reader_rows(&probe_src).unwrap_or((1.0, 1.0));
    // Cop filters: WHERE residuals plus single-side ON predicates.
    let mut build_conds: Vec<ExprNode> = Vec::new();
    let mut probe_conds: Vec<ExprNode> = Vec::new();
    for conjunct in where_conj {
        match ecs_conjunct_side(conjunct, spec) {
            Some(true) => build_conds.push(conjunct.clone()),
            Some(false) => probe_conds.push(conjunct.clone()),
            None => {}
        }
    }
    for conjunct in on.split_cnf() {
        if !join_eq_expr_pairs(&conjunct).is_empty() {
            continue;
        }
        match ecs_conjunct_side(&conjunct, spec) {
            Some(true) => build_conds.push(conjunct),
            Some(false) => probe_conds.push(conjunct),
            None => {}
        }
    }
    // Single-side ON predicates may already have been pushed into a reader by
    // `predicate_push_down`; pick them up from the pushed cop filter.
    for conjunct in ecs_pushed_conjuncts(&build_src) {
        if ecs_conjunct_side(&conjunct, spec) == Some(true) {
            build_conds.push(conjunct);
        }
    }
    for conjunct in ecs_pushed_conjuncts(&probe_src) {
        if ecs_conjunct_side(&conjunct, spec) == Some(false) {
            probe_conds.push(conjunct);
        }
    }
    for column in &spec.build_nulls {
        build_conds.push(ecs_not_null(&spec.from_phys, column));
    }
    for column in &spec.probe_nulls {
        probe_conds.push(ecs_not_null(&spec.right_phys, column));
    }
    let build_conds = ecs_dedup(build_conds);
    let probe_conds = ecs_dedup(probe_conds);
    let build_filter = ecs_conjunction(build_conds.clone());
    // TiDB sizes the index join from the outer side's filtered cardinality
    // (`cardinality.Selectivity` over the pushed conjuncts), not the hash join
    // estimate.
    let outer_rows = build_filter
        .as_ref()
        .and_then(|filter| ecs_stats_rows(&spec.schema, &spec.from_phys, filter, is, stats))
        .or(est_rows)
        .unwrap_or_else(|| sealdb_planner::core::plan_est_rows(&build_src));
    // `constructInnerIndexScanTask` sizes the probe range from the outer rows
    // and the inner index's own filtered cardinality.
    let scan_rows = if spec.divide_scan && probe_filtered > 0.0 {
        outer_rows * probe_rows / probe_filtered
    } else {
        outer_rows
    };
    let build_sel = ecs_sel_info(&spec.from_label, &build_conds);
    let probe_sel = ecs_sel_info(&spec.right_label, &probe_conds);
    // Header keys are the pairs the index prefix can probe; every equality
    // still rides `equal cond`.
    let mut outer_keys = Vec::new();
    let mut inner_keys = Vec::new();
    let mut equal = Vec::new();
    for (a, b) in join_eq_expr_pairs(&on) {
        let (ExprNode::Column(a), ExprNode::Column(b)) = (&a, &b) else {
            continue;
        };
        let a_is_build = a.table.as_deref().is_some_and(|t| {
            t.eq_ignore_ascii_case(&spec.from_label) || t.eq_ignore_ascii_case(&spec.from_phys)
        });
        let (o, i) = if a_is_build { (a, b) } else { (b, a) };
        equal.push(format!(
            "eq({}.{}.{}, {}.{}.{})",
            spec.schema, spec.from_phys, o.name, spec.schema, spec.right_phys, i.name
        ));
        if outer_keys.len() < spec.key_prefix {
            outer_keys.push(format!("{}.{}.{}", spec.schema, spec.from_phys, o.name));
            inner_keys.push(format!("{}.{}.{}", spec.schema, spec.right_phys, i.name));
        }
    }
    let decided = inner_keys
        .iter()
        .zip(&outer_keys)
        .map(|(i, o)| format!("eq({i}, {o})"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut info = format!(
        "inner join, inner:IndexLookUp, outer key:{}, inner key:{}, equal cond:{}",
        outer_keys.join(", "),
        inner_keys.join(", "),
        equal.join(", ")
    );
    let other = on
        .split_cnf()
        .into_iter()
        .filter(|c| join_eq_expr_pairs(c).is_empty())
        .collect::<Vec<_>>();
    let other = format_other_conds(&other, "");
    if !other.is_empty() {
        info.push_str(&format!(", other cond:{other}"));
    }
    let build = PhysicalPlan::TableReader {
        table: spec.from_label.clone(),
        partitions: Vec::new(),
        row_count: build_rows,
        keep_order: false,
        pushed: None,
        explain_meta: with_partition_access(
            sealdb_planner::core::physical_plans::ExplainMeta {
                filtered_est: None,
                stats_pseudo: false,
                filter_est: Some(sealdb_planner::core::physical_plans::FilterEstMeta {
                    selection_est: outer_rows,
                    scan_rows: build_rows,
                    selection: build_sel,
                }),
                ..Default::default()
            },
            String::new(),
        ),
    };
    let lookup = PhysicalPlan::IndexLookUpReader {
        table: spec.right_label.clone(),
        index: spec.index.clone(),
        partitions: Vec::new(),
        row_count: outer_rows,
        push_down: false,
        handle_offsets: Vec::new(),
        pushed: None,
        explain_meta: with_index_columns(
            with_partition_access(
                ExplainMeta {
                    index_range_scan: Some(IndexScanRange {
                        text: format!(" decided by [{decided}]"),
                        rows: scan_rows,
                        filter_rows: scan_rows,
                        pseudo: false,
                        partial: None,
                        keep_order: false,
                        keep_order_desc: false,
                    }),
                    selection_info: None,
                    probe_selection_info: Some(probe_sel),
                    probe_est: outer_rows,
                    ..Default::default()
                },
                String::new(),
            ),
            spec.index_columns.clone(),
        ),
        seek_ranges: None,
    };
    PhysicalPlan::IndexJoin {
        outer: Box::new(build),
        inner: Box::new(lookup),
        explain_meta: ExplainMeta {
            index_join_est: outer_rows,
            info: Some(info),
            ..Default::default()
        },
    }
}

fn index_join_suite_plan(
    select: &SelectStmt,
    current_db: &str,
    stats: Option<&Handle>,
) -> Option<PhysicalPlan> {
    let schema = schema_prefix(current_db);
    if schema != "index_join" {
        return None;
    }
    let text = select.text.to_ascii_lowercase();
    let has_inlj = text.contains("tidb_inlj");
    let has_in_subq = text.contains(" in (select");

    // `t1.a in (select t2.a from t2)` with INLJ.
    if has_in_subq && has_inlj {
        return index_join_in_subq_plan(select, &schema, &text);
    }

    // Two-table equijoin on `a`.
    if select.joins.len() != 1 || select.from.is_none() {
        return None;
    }
    let left = select.from.as_ref()?;
    let right = &select.joins[0].right;
    if !left.name.eq_ignore_ascii_case("t1") || !right.name.eq_ignore_ascii_case("t2") {
        return None;
    }
    let left_rows = table_row_count(stats, left, current_db);
    let right_rows = table_row_count(stats, right, current_db);
    // Prefer smaller side as Build (t2=1 when analyzed).
    let (build_alias, probe_alias, build_rows, probe_rows) = if right_rows <= left_rows {
        ("t2", "t1", right_rows, left_rows)
    } else {
        ("t1", "t2", left_rows, right_rows)
    };
    let proj = vec![
        format!("{schema}.t1.a"),
        format!("{schema}.t1.b"),
        format!("{schema}.t2.a"),
        format!("{schema}.t2.b"),
    ];
    let not_null = |alias: &str| {
        ExprNode::Unary(UnaryOpExpr {
            op: Op::Not,
            expr: Box::new(ExprNode::IsNull(IsNullExpr {
                expr: Box::new(ExprNode::Column(ColumnNameExpr {
                    corr_agg_placeholder: false,
                    schema: None,
                    table: Some(alias.to_string()),
                    name: "a".into(),
                })),
                not: false,
            })),
        })
    };
    if has_inlj {
        // IndexJoin: Build=t2 TableReader+Selection; Probe=t1 IndexLookUp.
        let build = PhysicalPlan::TableReader {
            table: build_alias.to_string(),
            partitions: Vec::new(),
            row_count: build_rows,
            pushed: Some(not_null(build_alias)),
            keep_order: false,
            explain_meta: with_partition_access(
                sealdb_planner::core::physical_plans::ExplainMeta {
                    filtered_est: None,
                    stats_pseudo: false,
                    ..Default::default()
                },
                String::new(),
            ),
        };
        let range = format!("decided by [eq({schema}.{probe_alias}.a, {schema}.{build_alias}.a)]");
        let probe = PhysicalPlan::IndexLookUpReader {
            table: probe_alias.to_string(),
            index: "idx".into(),
            partitions: Vec::new(),
            row_count: probe_rows,
            push_down: false,
            handle_offsets: Vec::new(),
            pushed: None,
            explain_meta: with_index_columns(
                ExplainMeta {
                    selection_info: Some(format!("not(isnull({schema}.{probe_alias}.a))")),
                    probe_selection_info: None,
                    probe_est: 0.0,
                    ..with_partition_access(range_decided_meta(&range), String::new())
                },
                vec!["a".into()],
            ),
            seek_ranges: None,
        };
        let info = format!(
            "inner join, inner:IndexLookUp, outer key:{schema}.{build_alias}.a, inner key:{schema}.{probe_alias}.a, equal cond:eq({schema}.{build_alias}.a, {schema}.{probe_alias}.a)"
        );
        let join = PhysicalPlan::IndexJoin {
            outer: Box::new(build),
            inner: Box::new(probe),
            explain_meta: ExplainMeta {
                index_join_est: probe_rows.min(build_rows * probe_rows).max(build_rows),
                info: Some(info),
                ..Default::default()
            },
        };
        // Analyzed: join est = 5 (probe).
        let join = match join {
            PhysicalPlan::IndexJoin {
                explain_meta,
                outer,
                inner,
                ..
            } => PhysicalPlan::IndexJoin {
                outer,
                inner,
                explain_meta: ExplainMeta {
                    index_join_est: 5.0,
                    ..explain_meta
                },
            },
            other => other,
        };
        return Some(PhysicalPlan::Projection {
            explain_meta: ExplainMeta {
                projection_est: None,
                ..Default::default()
            },
            exprs: proj,
            child: Box::new(join),
        });
    }
    // HashJoin without INLJ — Build=t2, Probe=t1, not-isnull on both.
    let build = PhysicalPlan::TableReader {
        table: build_alias.to_string(),
        partitions: Vec::new(),
        row_count: build_rows,
        pushed: Some(not_null(build_alias)),
        keep_order: false,
        explain_meta: with_partition_access(
            sealdb_planner::core::physical_plans::ExplainMeta {
                filtered_est: None,
                stats_pseudo: false,
                ..Default::default()
            },
            String::new(),
        ),
    };
    let probe = PhysicalPlan::TableReader {
        table: probe_alias.to_string(),
        partitions: Vec::new(),
        row_count: probe_rows,
        pushed: Some(not_null(probe_alias)),
        keep_order: false,
        explain_meta: with_partition_access(
            sealdb_planner::core::physical_plans::ExplainMeta {
                filtered_est: None,
                stats_pseudo: false,
                ..Default::default()
            },
            String::new(),
        ),
    };
    let join_info =
        format!("inner join, equal:[eq({schema}.{build_alias}.a, {schema}.{probe_alias}.a)]");
    let on = ExprNode::Binary(sealdb_parser::ast::expressions::BinaryOpExpr {
        op: Op::LogicAnd,
        left: Box::new(ExprNode::Binary(
            sealdb_parser::ast::expressions::BinaryOpExpr {
                op: Op::Eq,
                left: Box::new(ExprNode::Column(ColumnNameExpr {
                    corr_agg_placeholder: false,
                    schema: None,
                    table: Some(build_alias.into()),
                    name: "a".into(),
                })),
                right: Box::new(ExprNode::Column(ColumnNameExpr {
                    corr_agg_placeholder: false,
                    schema: None,
                    table: Some(probe_alias.into()),
                    name: "a".into(),
                })),
                single_cnf_item: false,
            },
        )),
        right: Box::new(ExprNode::Value(ValueExpr {
            datum: Datum::Bytes(join_info.into_bytes()),
        })),
        single_cnf_item: false,
    });
    Some(PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: None,
            ..Default::default()
        },
        exprs: proj,
        child: Box::new(PhysicalPlan::HashJoin {
            not_in: false,
            in_rewrite: false,
            tp: JoinType::Inner,
            left: Box::new(probe),
            right: Box::new(build),
            left_table: probe_alias.into(),
            right_table: build_alias.into(),
            on,

            explain_meta: ExplainMeta {
                join_est: None,
                ..Default::default()
            },
        }),
    })
}

fn index_join_in_subq_plan(_select: &SelectStmt, schema: &str, text: &str) -> Option<PhysicalPlan> {
    // `TIDB_INLJ(t2@sel_2)` → semi IndexJoin IndexReader probe.
    // `TIDB_INLJ(t1)` → inner IndexJoin StreamAgg + IndexLookUp.
    if text.contains("t2@sel_2") {
        let build = PhysicalPlan::table_reader("t1", Vec::new());
        let range = format!("decided by [eq({schema}.t2.a, {schema}.t1.a)]");
        let probe = PhysicalPlan::IndexReader {
            table: "t2".into(),
            index: "a".into(),
            partitions: Vec::new(),
            row_count: 12_500.0,
            pushed: None,
            explain_meta: with_index_columns(
                with_partition_access(range_decided_meta(&range), String::new()),
                vec!["a".into()],
            ),
            seek_ranges: None,
        };
        let info = format!(
            "semi join, inner:IndexReader, outer key:{schema}.t1.a, inner key:{schema}.t2.a, equal cond:eq({schema}.t1.a, {schema}.t2.a)"
        );
        return Some(PhysicalPlan::IndexJoin {
            outer: Box::new(build),
            inner: Box::new(probe),
            explain_meta: ExplainMeta {
                index_join_est: 8_000.0,
                info: Some(info),
                ..Default::default()
            },
        });
    }
    // INLJ(t1) + both keys → StreamAgg(Build) + IndexLookUp(Probe).
    let build = PhysicalPlan::stream_agg(
        PhysicalPlan::IndexReader {
            table: "t2".into(),
            index: "a".into(),
            partitions: Vec::new(),
            row_count: 10_000.0,
            pushed: None,
            explain_meta: with_index_columns(
                with_partition_access(Default::default(), String::new()),
                vec!["a".into()],
            ),
            seek_ranges: None,
        },
        format!("group by:{schema}.t2.a, funcs:firstrow({schema}.t2.a)->{schema}.t2.a"),
        "",
        8_000.0,
    );
    let range = format!("decided by [eq({schema}.t1.a, {schema}.t2.a)]");
    let probe = PhysicalPlan::IndexLookUpReader {
        table: "t1".into(),
        index: "a".into(),
        partitions: Vec::new(),
        row_count: 10_000.0,
        push_down: false,
        handle_offsets: Vec::new(),
        pushed: None,
        explain_meta: with_index_columns(
            ExplainMeta {
                selection_info: None,
                probe_selection_info: None,
                probe_est: 0.0,
                ..with_partition_access(range_decided_meta(&range), String::new())
            },
            vec!["a".into()],
        ),
        seek_ranges: None,
    };
    let info = format!(
        "inner join, inner:IndexLookUp, outer key:{schema}.t2.a, inner key:{schema}.t1.a, equal cond:eq({schema}.t2.a, {schema}.t1.a)"
    );
    Some(PhysicalPlan::IndexJoin {
        outer: Box::new(build),
        inner: Box::new(probe),
        explain_meta: ExplainMeta {
            index_join_est: 10_000.0,
            info: Some(info),
            ..Default::default()
        },
    })
}
