#![forbid(unsafe_code)]

pub mod builtin_arithmetic;
pub mod builtin_binary_plan;
pub mod builtin_cast;
pub mod builtin_compare;
pub mod builtin_control;
pub mod builtin_op;
pub mod constant;
pub mod encryption;
pub mod evaluator;
pub mod exectime;
pub mod funcs;
pub mod memquota;
pub mod plancodec;
pub mod sequence;
pub mod shard;
pub mod sql_digest;
pub mod stmt_summary;
pub mod vectorized;

pub use memquota::{
    OomAction, consume_query_mem, datum_mem_size, query_mem_oom_action, query_mem_quota,
    query_mem_usage, reset_query_mem_usage, row_mem_size, rows_mem_size, set_connection_id,
    set_query_mem_oom_action, set_query_mem_quota,
};

pub use evaluator::{
    DEFAULT_ANALYZE_VERSION, DEFAULT_MERGE_JOIN_CONCURRENCY, DEFAULT_WINDOW_CONCURRENCY,
    DivByZeroMode, NOTE_WARNING_BASE, agg_order_by_param, allow_auto_increment_in_generated,
    allow_auto_random_explicit_insert, allow_write_row_id, analyze_version, block_encryption_mode,
    check_mb4_value, clear_binary_columns, clear_column_charsets, clear_float_columns,
    clear_json_columns, clear_warnings, client_charset_bytes, collation_ci, collation_mode,
    column_base_is_binary, column_base_is_float, column_decimal_scale, column_float_decimal,
    column_numeric_decimal_scale, compare_json_values, compare_under, connection_charset_bytes,
    current_db_name, current_last_insert_id, current_resource_group, current_role_identity,
    current_user_identity, datum_sql_cmp, datum_sql_eq, decimal_coerce_datum,
    default_utf8mb4_collation, encode_result_data, encode_result_meta, eval_expr,
    eval_expr_with_row, eval_filter, eval_where_text, format_timestamp_display,
    locate_partition_for_row, mem_table_like, mem_table_regexp, merge_join_concurrency,
    note_binary_column, note_binary_columns_from_table, note_binary_value,
    note_column_charsets_from_table, note_float_column, note_float_columns_from_table,
    note_float_decimal_output, note_json_column, note_message, note_select_float_outputs,
    note_warning, session_collation, session_local_time_exists, session_local_to_utc,
    session_local_to_utc_gap_shift, session_local_to_utc_unambiguous, set_agg_order_by_param,
    set_analyze_version, set_block_encryption_mode, set_client_charset, set_current_dml_table,
    set_current_resource_group, set_current_role, set_current_user_identity,
    set_default_utf8mb4_collation, set_default_week_format, set_last_insert_id,
    set_merge_join_concurrency, set_results_charset, set_row_count, set_session_collation,
    set_session_timestamp, set_window_concurrency, shift_time_minutes, skip_ascii_check,
    skip_utf8_check, sql_mode_flag, strict_double_type_check, strict_not_null_check,
    take_binary_value, take_warnings, take_warnings_from, time_to_unix_millis, truthy,
    unified_decimal_scale, utc_to_session_local, validate_string_cmp_literals,
    validate_string_cmp_literals_on, warnings_len, window_concurrency,
    with_allow_auto_increment_in_generated, with_allow_auto_random_explicit_insert,
    with_allow_write_row_id, with_ambiguous_take_first, with_block_encryption_mode,
    with_charset_checks, with_collation, with_collation_ci, with_current_db,
    with_default_expr_eval, with_div_by_zero_mode, with_field_list_column_context,
    with_ignore_expr_errors, with_index_dst_double, with_insert_value_eval, with_sql_mode,
    with_statement_now, with_strict_dml, with_strict_double_type_check, with_strict_not_null_check,
    with_suppressed_warnings, with_time_zone, with_user_vars,
};
pub use funcs::{FuncCategory, FuncMeta, builtin_list, check_arg_count, implemented_names, lookup};
pub use sealdb_util::collate::CollateMode;
pub use sql_digest::{
    has_process_privilege, lookup_normalized, record_sql as record_sql_digest,
    set_has_process_privilege, sql_digest,
};
pub use vectorized::{VecEval, VecExprStub};
