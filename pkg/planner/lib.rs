#![forbid(unsafe_code)]

/// Cascades reference scaffold; not part of production plan building (ADR-0012).
#[cfg(any(test, feature = "cascades-scaffold"))]
pub mod cascades;
pub mod core;
pub mod implementation;
pub mod property;
pub mod util;

pub use core::{
    ApplyForm, DdlKind, ExplainMeta, ILP_POLICY_AFFINITY_FORCE, ILP_POLICY_FORCE,
    ILP_POLICY_HINT_ONLY, InstancePlanCache, JoinType, LRUPlanCache, ParamTypeSig,
    PartitionPruneMode, PhysicalPlan, PlanBuilder, PlanCacheValue, PlannerBlacklist, agg_push_down,
    cost_model_version, derive_topn, distsql_scan_concurrency, enable_extended_stats,
    expand_natural_joins, fix_control_47400_enabled, fix_control_52869_enabled,
    hashagg_cpu_amortized, hint_semantic_warnings, index_join_double_read_penalty_rate,
    index_merge_hint_table_warnings, inl_join_inapplicable_warnings, insubq_to_join_and_agg,
    join_reorder_through_sel, limit_push_down_threshold, mark_json_temporal_cast_fields,
    merged_star_columns, merged_star_visible_columns, normalize_bit_constants,
    normalize_comparison_literals, normalize_control_literals, normalize_enum_constants,
    normalize_expr_name, normalize_prep_cache_key, opt_enable_correlation_adjustment,
    opt_range_max_size, plan_cache_shape, plan_contains_apply, plan_est_rows, plan_memory_usage,
    push_topn_to_cop, select_output_field_types, set_advanced_join_hint,
    set_default_string_match_selectivity, set_enable_extended_stats, set_join_reorder_through_sel,
    set_limit_push_down_threshold, set_limit_to_cop_hint, set_opt_enable_correlation_adjustment,
    set_opt_fix_control_52869, set_opt_partial_ordered_index_for_topn, set_opt_range_max_size,
    set_track_aggregate_memory_usage, setop_compare_field_types, stmt_has_natural_join,
    take_index_lookup_pushdown_warnings, unify_setop_field_types, unify_union_field_type,
    using_dropped_columns, with_agg_push_down, with_cost_model_version, with_derive_topn,
    with_dirty_tables, with_distsql_scan_concurrency, with_explicit_txn, with_force_inline_cte,
    with_foreign_key_checks, with_hashagg_concurrency, with_index_join_double_read_penalty_rate,
    with_index_lookup_concurrency, with_index_lookup_pushdown_policy,
    with_inl_join_inner_multi_pattern, with_insubq_to_join_and_agg, with_opt_fix_control_52869,
    with_planner_blacklist, with_recursive_cte_scope, with_stable_result_mode,
};
