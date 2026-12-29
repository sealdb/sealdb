/// Virtual INFORMATION_SCHEMA tables (TiDB `pkg/infoschema/tables.go`).
/// Completeness wave: cluster/TiKV/processlist I_S, SESSION_VARIABLES from live session.
use crate::InfoSchema;
use sealdb_errno::{ERR_NO_SUCH_TABLE, Error, Result};
use sealdb_meta::{IndexInfo, PartitionType, TableInfo};
use sealdb_types::Datum;

pub fn virtual_rows(table: &str, is: &InfoSchema) -> Result<(Vec<String>, Vec<Vec<Datum>>)> {
    match table.to_ascii_lowercase().as_str() {
        "schemata" => Ok(schemata(is, None)),
        "session_variables" => Ok(variable_rows(crate::infoschema::thread_session_variables())),
        "global_variables" => Ok(variable_rows(crate::infoschema::thread_global_variables())),
        "metrics_tables" => Ok(metrics_tables()),
        "user_privileges" => Ok(empty(&[
            "GRANTEE",
            "TABLE_CATALOG",
            "PRIVILEGE_TYPE",
            "IS_GRANTABLE",
        ])),
        "profiling" => Ok(profiling()),
        "tables" => Ok(tables(is)),
        "columns" => Ok(columns(is)),
        "statistics" => Ok(statistics(is)),
        // TiDB `column_statistics` (histogram JSON per indexed column); the
        // engine keeps no histogram store, so expose the layout with no rows.
        "column_statistics" => Ok(empty(&[
            "SCHEMA_NAME",
            "TABLE_NAME",
            "COLUMN_NAME",
            "HISTOGRAM",
        ])),
        "tidb_indexes" => Ok(tidb_indexes(is)),
        // TiDB `information_schema.TIDB_INDEX_USAGE`: per-index runtime usage
        // counters. The engine keeps no usage store, so every index (except an
        // integer primary-key handle, which is not an index) reports zeros.
        "tidb_index_usage" => Ok(tidb_index_usage(is)),
        "key_column_usage" => Ok(key_column_usage(is)),
        "table_constraints" => Ok(table_constraints(is)),
        "partitions" => Ok(partitions(is)),
        "processlist" => Ok(processlist()),
        "ddl_jobs" => Ok(ddl_jobs()),
        "attributes" => Ok(attributes(is)),
        // TiDB `CLUSTER_*` information_schema tables: the privilege
        // check happens in the planner (CONFIG / PROCESS), the tables
        // themselves yield no rows here.
        "cluster_config" => Ok(empty(&["TYPE", "INSTANCE", "KEY", "VALUE"])),
        "cluster_hardware" | "cluster_load" => Ok(empty(&[
            "TYPE",
            "INSTANCE",
            "DEVICE_TYPE",
            "DEVICE_NAME",
            "NAME",
            "VALUE",
        ])),
        "cluster_info" => Ok(empty(&[
            "TYPE",
            "INSTANCE",
            "STATUS_ADDRESS",
            "VERSION",
            "GIT_HASH",
            "START_TIME",
            "UPTIME",
            "SERVER_ID",
        ])),
        "cluster_systeminfo" => Ok(empty(&[
            "TYPE",
            "INSTANCE",
            "SYSTEM_TYPE",
            "SYSTEM_NAME",
            "NAME",
            "VALUE",
        ])),
        "cluster_log" => Ok(empty(&["TIME", "TYPE", "INSTANCE", "LEVEL", "MESSAGE"])),
        // TiDB `PERFORMANCE_SCHEMA.tikv_profile_cpu` (perfschema DDL): the
        // profile rows come from TiKV's profiler, which the engine does not
        // collect, but the column layout still answers EXPLAIN.
        "tikv_profile_cpu" => Ok(empty(&[
            "ADDRESS",
            "FUNCTION",
            "PERCENT_ABS",
            "PERCENT_REL",
            "ROOT_CHILD",
            "DEPTH",
            "FILE",
        ])),
        // Rows are produced by the executor (session-filtered grants).
        "schema_privileges" => Ok(empty(&[
            "GRANTEE",
            "TABLE_CATALOG",
            "TABLE_SCHEMA",
            "PRIVILEGE_TYPE",
            "IS_GRANTABLE",
        ])),
        "table_privileges" => Ok(empty(&[
            "GRANTEE",
            "TABLE_CATALOG",
            "TABLE_SCHEMA",
            "TABLE_NAME",
            "PRIVILEGE_TYPE",
            "IS_GRANTABLE",
        ])),
        "column_privileges" => Ok(empty(&[
            "GRANTEE",
            "TABLE_CATALOG",
            "TABLE_SCHEMA",
            "TABLE_NAME",
            "COLUMN_NAME",
            "PRIVILEGE_TYPE",
            "IS_GRANTABLE",
        ])),
        // Deadlock history tables. The engine keeps no deadlock-detection
        // history, so expose TiDB's column layout with no rows; the PROCESS
        // privilege gate lives in the session planner (see `SELECT` handling).
        "deadlocks" => Ok(empty(&[
            "DEADLOCK_ID",
            "OCCUR_TIME",
            "RETRYABLE",
            "TRY_LOCK_TRX_ID",
            "CURRENT_SQL_DIGEST",
            "CURRENT_SQL_DIGEST_TEXT",
            "KEY",
            "KEY_INFO",
            "TRX_HOLDING_LOCK",
        ])),
        "cluster_deadlocks" => Ok(empty(&[
            "INSTANCE",
            "DEADLOCK_ID",
            "OCCUR_TIME",
            "RETRYABLE",
            "TRY_LOCK_TRX_ID",
            "CURRENT_SQL_DIGEST",
            "CURRENT_SQL_DIGEST_TEXT",
            "KEY",
            "KEY_INFO",
            "TRX_HOLDING_LOCK",
        ])),
        // Statement-summary tables: the executor fills the rows from the
        // collector; this is TiDB v8.5.8 `tableStatementsSummaryCols` order.
        "statements_summary" | "statements_summary_history" => Ok(empty(&[
            "SUMMARY_BEGIN_TIME",
            "SUMMARY_END_TIME",
            "STMT_TYPE",
            "SCHEMA_NAME",
            "DIGEST",
            "DIGEST_TEXT",
            "TABLE_NAMES",
            "INDEX_NAMES",
            "SAMPLE_USER",
            "EXEC_COUNT",
            "SUM_ERRORS",
            "SUM_WARNINGS",
            "SUM_LATENCY",
            "MAX_LATENCY",
            "MIN_LATENCY",
            "AVG_LATENCY",
            "AVG_PARSE_LATENCY",
            "MAX_PARSE_LATENCY",
            "AVG_COMPILE_LATENCY",
            "MAX_COMPILE_LATENCY",
            "SUM_COP_TASK_NUM",
            "MAX_COP_PROCESS_TIME",
            "MAX_COP_PROCESS_ADDRESS",
            "MAX_COP_WAIT_TIME",
            "MAX_COP_WAIT_ADDRESS",
            "AVG_PROCESS_TIME",
            "MAX_PROCESS_TIME",
            "AVG_WAIT_TIME",
            "MAX_WAIT_TIME",
            "AVG_BACKOFF_TIME",
            "MAX_BACKOFF_TIME",
            "AVG_TOTAL_KEYS",
            "MAX_TOTAL_KEYS",
            "AVG_PROCESSED_KEYS",
            "MAX_PROCESSED_KEYS",
            "AVG_ROCKSDB_DELETE_SKIPPED_COUNT",
            "MAX_ROCKSDB_DELETE_SKIPPED_COUNT",
            "AVG_ROCKSDB_KEY_SKIPPED_COUNT",
            "MAX_ROCKSDB_KEY_SKIPPED_COUNT",
            "AVG_ROCKSDB_BLOCK_CACHE_HIT_COUNT",
            "MAX_ROCKSDB_BLOCK_CACHE_HIT_COUNT",
            "AVG_ROCKSDB_BLOCK_READ_COUNT",
            "MAX_ROCKSDB_BLOCK_READ_COUNT",
            "AVG_ROCKSDB_BLOCK_READ_BYTE",
            "MAX_ROCKSDB_BLOCK_READ_BYTE",
            "AVG_PREWRITE_TIME",
            "MAX_PREWRITE_TIME",
            "AVG_COMMIT_TIME",
            "MAX_COMMIT_TIME",
            "AVG_GET_COMMIT_TS_TIME",
            "MAX_GET_COMMIT_TS_TIME",
            "AVG_COMMIT_BACKOFF_TIME",
            "MAX_COMMIT_BACKOFF_TIME",
            "AVG_RESOLVE_LOCK_TIME",
            "MAX_RESOLVE_LOCK_TIME",
            "AVG_LOCAL_LATCH_WAIT_TIME",
            "MAX_LOCAL_LATCH_WAIT_TIME",
            "AVG_WRITE_KEYS",
            "MAX_WRITE_KEYS",
            "AVG_WRITE_SIZE",
            "MAX_WRITE_SIZE",
            "AVG_PREWRITE_REGIONS",
            "MAX_PREWRITE_REGIONS",
            "AVG_TXN_RETRY",
            "MAX_TXN_RETRY",
            "SUM_EXEC_RETRY",
            "SUM_EXEC_RETRY_TIME",
            "SUM_BACKOFF_TIMES",
            "BACKOFF_TYPES",
            "AVG_MEM",
            "MAX_MEM",
            "AVG_DISK",
            "MAX_DISK",
            "AVG_KV_TIME",
            "AVG_PD_TIME",
            "AVG_BACKOFF_TOTAL_TIME",
            "AVG_WRITE_SQL_RESP_TIME",
            "AVG_TIDB_CPU_TIME",
            "AVG_TIKV_CPU_TIME",
            "MAX_RESULT_ROWS",
            "MIN_RESULT_ROWS",
            "AVG_RESULT_ROWS",
            "PREPARED",
            "AVG_AFFECTED_ROWS",
            "FIRST_SEEN",
            "LAST_SEEN",
            "PLAN_IN_CACHE",
            "PLAN_CACHE_HITS",
            "PLAN_IN_BINDING",
            "QUERY_SAMPLE_TEXT",
            "PREV_SAMPLE_TEXT",
            "PLAN_DIGEST",
            "PLAN",
            "BINARY_PLAN",
            "CHARSET",
            "COLLATION",
            "PLAN_HINT",
            "MAX_REQUEST_UNIT_READ",
            "AVG_REQUEST_UNIT_READ",
            "MAX_REQUEST_UNIT_WRITE",
            "AVG_REQUEST_UNIT_WRITE",
            "MAX_QUEUED_RC_TIME",
            "AVG_QUEUED_RC_TIME",
            "RESOURCE_GROUP",
            "PLAN_CACHE_UNQUALIFIED",
            "PLAN_CACHE_UNQUALIFIED_LAST_REASON",
            "STORAGE_KV",
            "STORAGE_MPP",
        ])),
        "inspection_rules" => Ok(inspection_rules()),
        // `VARIABLES_INFO` needs the live GLOBAL overrides, which only the
        // executor's domain knows about; the executor fills it.
        "variables_info" => Ok(empty(&[
            "VARIABLE_NAME",
            "VARIABLE_SCOPE",
            "DEFAULT_VALUE",
            "CURRENT_VALUE",
            "MIN_VALUE",
            "MAX_VALUE",
            "POSSIBLE_VALUES",
            "IS_NOOP",
        ])),
        "character_sets" => Ok(character_sets()),
        "collations" => Ok(collations()),
        "collation_character_set_applicability" => Ok(collation_applicability()),
        "engines" => Ok(engines()),
        "views" => Ok(views(is)),
        "referential_constraints" => Ok(referential_constraints(is)),
        "sequences" => Ok(sequences(is)),
        "check_constraints" => Ok(check_constraints(is)),
        "tidb_check_constraints" => Ok(tidb_check_constraints(is)),
        "triggers" => Ok(empty(&[
            "TRIGGER_SCHEMA",
            "TRIGGER_NAME",
            "EVENT_OBJECT_TABLE",
        ])),
        "routines" => Ok(empty(&["ROUTINE_SCHEMA", "ROUTINE_NAME", "ROUTINE_TYPE"])),
        // `information_schema.slow_query` reads the slow log. The engine keeps
        // no slow-log store, so expose TiDB's column layout with no rows.
        "slow_query" => Ok(empty(&[
            "Time",
            "TxnStart",
            "Conn_ID",
            "Query_time",
            "DB",
            "Index_names",
            "Is_internal",
            "Digest",
            "Stats_info",
            "Cop_time",
            "Process_time",
            "Wait_time",
            "Backoff_time",
            "LockKeys_time",
            "Request_count",
            "Total_keys",
            "Process_keys",
            "Result_rows",
            "Succ",
            "IsExplicitTxn",
            "IsWriteCacheTable",
            "Plan_from_cache",
            "Plan_from_binding",
            "Is_prepared",
            "Plan",
            "Plan_digest",
            "Prev_stmt",
            "Query",
        ])),
        // `mysql.stats_*` (TiDB's statistics system tables), read from the
        // statistics handle so `select … from mysql.stats_meta` works.
        "stats_meta" => Ok(stats_meta(is)),
        "stats_histograms" => Ok(stats_histograms(is)),
        "stats_buckets" => Ok(stats_buckets(is)),
        "stats_top_n" => Ok(stats_top_n(is)),
        "stats_fm_sketch" => Ok(stats_fm_sketch(is)),
        "stats_table_locked" => Ok(stats_table_locked(is)),
        "stats_extended" => Ok(stats_extended(is)),
        // `mysql.bind_info` rows carry session bindings from the domain; the
        // executor fills them, this exposes the column layout.
        "bind_info" => Ok((
            vec![
                "original_sql".to_string(),
                "normalized_sql".to_string(),
                "sql_digest".to_string(),
                "plan_digest".to_string(),
                "bind_sql".to_string(),
                "status".to_string(),
                "create_time".to_string(),
                "update_time".to_string(),
                "charset".to_string(),
                "collation".to_string(),
                "source".to_string(),
                "sql_mode".to_string(),
                "hint".to_string(),
            ],
            Vec::new(),
        )),
        // `mysql.tables_priv` rows come from the privilege manager; the
        // executor materializes them, this exposes the column layout for
        // EXPLAIN and predicate push-down.
        "tables_priv" => Ok(empty(&[
            "Host",
            "DB",
            "User",
            "Table_name",
            "Grantor",
            "Timestamp",
            "Table_priv",
            "Column_priv",
        ])),
        // `mysql.columns_priv` / `mysql.global_grants` are backed by the
        // privilege manager as well (one row per column grant / dynamic
        // privilege).
        "columns_priv" => Ok(empty(&[
            "Host",
            "DB",
            "User",
            "Table_name",
            "Column_name",
            "Timestamp",
            "Column_priv",
        ])),
        "global_grants" => Ok(empty(&["USER", "HOST", "PRIV", "WITH_GRANT_OPTION"])),
        other => Err(Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table 'information_schema.{other}' doesn't exist"),
        )),
    }
}

/// Column names a virtual table exposes, without building its rows.
/// TiDB `PERFORMANCE_SCHEMA` profile memtables (`pkg/infoschema/perfschema`,
/// DDL names are lowercase unlike the uppercase `INFORMATION_SCHEMA` views).
pub fn is_performance_schema_table(table: &str) -> bool {
    let name = table.to_ascii_lowercase();
    name == "tikv_profile_cpu"
        || name.starts_with("tidb_profile_")
        || name.starts_with("pd_profile_")
}

pub fn virtual_columns(table: &str) -> Vec<String> {
    let empty = InfoSchema::empty();
    virtual_rows(table, &empty)
        .map(|(columns, _)| columns)
        .unwrap_or_default()
}

fn processlist() -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec![
        "ID".to_string(),
        "USER".to_string(),
        "HOST".to_string(),
        "DB".to_string(),
        "COMMAND".to_string(),
        "TIME".to_string(),
        "STATE".to_string(),
        "INFO".to_string(),
        "RESOURCE_GROUP".to_string(),
        "DIGEST".to_string(),
    ];
    let mut rows = Vec::new();
    if let Some(p) = crate::infoschema::thread_process() {
        let digest = sealdb_expression::sql_digest(&p.info);
        rows.push(vec![
            Datum::U64(p.id),
            bytes(&p.user),
            bytes(&p.host),
            bytes(&p.db),
            bytes(&p.command),
            Datum::I64(p.time),
            bytes(&p.state),
            bytes(&p.info),
            bytes(&p.resource_group),
            bytes(&digest),
        ]);
    }
    (schema, rows)
}

/// `information_schema.ddl_jobs`: TiDB's `ADMIN SHOW DDL JOBS` catalog. The
/// executing session publishes the domain's jobs for the statement.
fn ddl_jobs() -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec![
        "JOB_ID".to_string(),
        "DB_NAME".to_string(),
        "TABLE_NAME".to_string(),
        "JOB_TYPE".to_string(),
        "SCHEMA_STATE".to_string(),
        "SCHEMA_ID".to_string(),
        "TABLE_ID".to_string(),
        "ROW_COUNT".to_string(),
        "CREATE_TIME".to_string(),
        "START_TIME".to_string(),
        "END_TIME".to_string(),
        "STATE".to_string(),
        "QUERY".to_string(),
    ];
    let rows = crate::infoschema::thread_ddl_jobs()
        .into_iter()
        .map(|job| {
            vec![
                Datum::I64(job.id),
                bytes(&job.db_name),
                bytes(&job.table_name),
                bytes(&job.job_type),
                bytes(&job.schema_state),
                Datum::I64(0),
                Datum::I64(0),
                Datum::I64(0),
                Datum::Time(sealdb_types::Time::from_unix_secs(
                    job.start_time.unwrap_or(0),
                    sealdb_types::TimeType::Datetime,
                )),
                job.start_time.map_or(Datum::Null, |t| {
                    Datum::Time(sealdb_types::Time::from_unix_secs(
                        t,
                        sealdb_types::TimeType::Datetime,
                    ))
                }),
                job.end_time.map_or(Datum::Null, |t| {
                    Datum::Time(sealdb_types::Time::from_unix_secs(
                        t,
                        sealdb_types::TimeType::Datetime,
                    ))
                }),
                bytes(&job.state),
                bytes(if job.query.is_empty() {
                    &job.job_type
                } else {
                    &job.query
                }),
            ]
        })
        .collect();
    (schema, rows)
}

pub fn schemata(
    is: &InfoSchema,
    visible: Option<&std::collections::HashSet<String>>,
) -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec![
        "CATALOG_NAME".to_string(),
        "SCHEMA_NAME".to_string(),
        "DEFAULT_CHARACTER_SET_NAME".to_string(),
        "DEFAULT_COLLATION_NAME".to_string(),
        "SQL_PATH".to_string(),
        "TIDB_PLACEMENT_POLICY_NAME".to_string(),
    ];
    let mut rows = vec![schema_row("INFORMATION_SCHEMA")];
    for db in is.all_schemas() {
        if db.name.l() == "information_schema" {
            continue;
        }
        if let Some(visible) = visible
            && !visible.contains(&db.name.l().to_ascii_lowercase())
        {
            continue;
        }
        rows.push(schema_row(db.name.o()));
    }
    (schema, rows)
}

fn schema_row(name: &str) -> Vec<Datum> {
    vec![
        bytes("def"),
        bytes(name),
        bytes("utf8mb4"),
        bytes("utf8mb4_bin"),
        Datum::Null,
        Datum::Null,
    ]
}

fn variable_rows(rows: Vec<(String, String)>) -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec!["VARIABLE_NAME".to_string(), "VARIABLE_VALUE".to_string()];
    let rows = rows
        .into_iter()
        .map(|(name, value)| vec![bytes(&name), bytes(&value)])
        .collect();
    (schema, rows)
}

fn metrics_tables() -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec![
        "TABLE_NAME".to_string(),
        "PROMQL".to_string(),
        "LABELS".to_string(),
        "QUANTILE".to_string(),
        "COMMENT".to_string(),
    ];
    let rows = crate::metric_tables::METRIC_TABLE_DEFS
        .iter()
        .map(|(name, promql, labels, quantile, comment)| {
            vec![
                bytes(name),
                bytes(promql),
                bytes(labels),
                Datum::F64(*quantile),
                bytes(comment),
            ]
        })
        .collect();
    (schema, rows)
}

/// TiDB `autoid.InformationSchemaDBID` (`SystemSchemaIDFlag | 1`).
const INFO_SCHEMA_DB_ID: i64 = 1 << 62 | 1;

/// TiDB `tableIDMap` (`pkg/infoschema/tables.go`): the offset of every
/// `information_schema` virtual table from `INFO_SCHEMA_DB_ID`. The gaps mirror
/// TiDB's historical numbering (slot 66 is a removed table; `def` owns 9), so
/// the ids stay byte-for-byte compatible with TiDB.
const INFO_SCHEMA_TABLE_IDS: &[(&str, i64)] = &[
    ("SCHEMATA", 1),
    ("TABLES", 2),
    ("COLUMNS", 3),
    ("COLUMN_STATISTICS", 4),
    ("STATISTICS", 5),
    ("CHARACTER_SETS", 6),
    ("COLLATIONS", 7),
    ("FILES", 8),
    ("PROFILING", 10),
    ("PARTITIONS", 11),
    ("KEY_COLUMN_USAGE", 12),
    ("REFERENTIAL_CONSTRAINTS", 13),
    ("SESSION_VARIABLES", 14),
    ("PLUGINS", 15),
    ("TABLE_CONSTRAINTS", 16),
    ("TRIGGERS", 17),
    ("USER_PRIVILEGES", 18),
    ("SCHEMA_PRIVILEGES", 19),
    ("TABLE_PRIVILEGES", 20),
    ("COLUMN_PRIVILEGES", 21),
    ("ENGINES", 22),
    ("VIEWS", 23),
    ("ROUTINES", 24),
    ("PARAMETERS", 25),
    ("EVENTS", 26),
    ("GLOBAL_STATUS", 27),
    ("GLOBAL_VARIABLES", 28),
    ("SESSION_STATUS", 29),
    ("OPTIMIZER_TRACE", 30),
    ("TABLESPACES", 31),
    ("COLLATION_CHARACTER_SET_APPLICABILITY", 32),
    ("PROCESSLIST", 33),
    ("TIDB_INDEXES", 34),
    ("SLOW_QUERY", 35),
    ("TIDB_HOT_REGIONS", 36),
    ("TIKV_STORE_STATUS", 37),
    ("ANALYZE_STATUS", 38),
    ("TIKV_REGION_STATUS", 39),
    ("TIKV_REGION_PEERS", 40),
    ("TIDB_SERVERS_INFO", 41),
    ("CLUSTER_INFO", 42),
    ("CLUSTER_CONFIG", 43),
    ("CLUSTER_LOAD", 44),
    ("TIFLASH_REPLICA", 45),
    ("CLUSTER_SLOW_QUERY", 46),
    ("CLUSTER_PROCESSLIST", 47),
    ("CLUSTER_LOG", 48),
    ("CLUSTER_HARDWARE", 49),
    ("CLUSTER_SYSTEMINFO", 50),
    ("INSPECTION_RESULT", 51),
    ("METRICS_SUMMARY", 52),
    ("METRICS_SUMMARY_BY_LABEL", 53),
    ("METRICS_TABLES", 54),
    ("INSPECTION_SUMMARY", 55),
    ("INSPECTION_RULES", 56),
    ("DDL_JOBS", 57),
    ("SEQUENCES", 58),
    ("STATEMENTS_SUMMARY", 59),
    ("STATEMENTS_SUMMARY_HISTORY", 60),
    ("CLUSTER_STATEMENTS_SUMMARY", 61),
    ("CLUSTER_STATEMENTS_SUMMARY_HISTORY", 62),
    ("TABLE_STORAGE_STATS", 63),
    ("TIFLASH_TABLES", 64),
    ("TIFLASH_SEGMENTS", 65),
    ("CLIENT_ERRORS_SUMMARY_GLOBAL", 67),
    ("CLIENT_ERRORS_SUMMARY_BY_USER", 68),
    ("CLIENT_ERRORS_SUMMARY_BY_HOST", 69),
    ("TIDB_TRX", 70),
    ("CLUSTER_TIDB_TRX", 71),
    ("DEADLOCKS", 72),
    ("CLUSTER_DEADLOCKS", 73),
    ("DATA_LOCK_WAITS", 74),
    ("STATEMENTS_SUMMARY_EVICTED", 75),
    ("CLUSTER_STATEMENTS_SUMMARY_EVICTED", 76),
    ("ATTRIBUTES", 77),
    ("TIDB_HOT_REGIONS_HISTORY", 78),
    ("PLACEMENT_POLICIES", 79),
    ("TRX_SUMMARY", 80),
    ("CLUSTER_TRX_SUMMARY", 81),
    ("VARIABLES_INFO", 82),
    ("USER_ATTRIBUTES", 83),
    ("MEMORY_USAGE", 84),
    ("MEMORY_USAGE_OPS_HISTORY", 85),
    ("CLUSTER_MEMORY_USAGE", 86),
    ("CLUSTER_MEMORY_USAGE_OPS_HISTORY", 87),
    ("RESOURCE_GROUPS", 88),
    ("RUNAWAY_WATCHES", 89),
    ("CHECK_CONSTRAINTS", 90),
    ("TIDB_CHECK_CONSTRAINTS", 91),
    ("KEYWORDS", 92),
    ("TIDB_INDEX_USAGE", 93),
    ("CLUSTER_TIDB_INDEX_USAGE", 94),
    ("TIFLASH_INDEXES", 95),
];

/// TiDB `information_schema.tables` sharding info column
/// (`infoschema.GetShardingInfo`).
fn sharding_info(table: &TableInfo, db: &str) -> Datum {
    if table.is_view() || db.eq_ignore_ascii_case("information_schema") {
        return Datum::Null;
    }
    if let Some(bits) = table.columns.iter().find_map(|col| col.auto_random) {
        return bytes(&format!("PK_AUTO_RANDOM_BITS={bits}"));
    }
    if table.shard_row_id_bits > 0 {
        return bytes(&format!("SHARD_BITS={}", table.shard_row_id_bits));
    }
    if table.pk_is_handle {
        bytes("NOT_SHARDED(PK_IS_HANDLE)")
    } else {
        bytes("NOT_SHARDED")
    }
}

fn tables(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec![
        "TABLE_CATALOG".to_string(),
        "TABLE_SCHEMA".to_string(),
        "TABLE_NAME".to_string(),
        "TABLE_TYPE".to_string(),
        "ENGINE".to_string(),
        "VERSION".to_string(),
        "ROW_FORMAT".to_string(),
        "TABLE_ROWS".to_string(),
        "AVG_ROW_LENGTH".to_string(),
        "DATA_LENGTH".to_string(),
        "MAX_DATA_LENGTH".to_string(),
        "INDEX_LENGTH".to_string(),
        "DATA_FREE".to_string(),
        "AUTO_INCREMENT".to_string(),
        "CREATE_TIME".to_string(),
        "UPDATE_TIME".to_string(),
        "CHECK_TIME".to_string(),
        "TABLE_COLLATION".to_string(),
        "CHECKSUM".to_string(),
        "CREATE_OPTIONS".to_string(),
        "TABLE_COMMENT".to_string(),
        "TIDB_TABLE_ID".to_string(),
        "TIDB_ROW_ID_SHARDING_INFO".to_string(),
        "TIDB_PK_TYPE".to_string(),
        "TIDB_PLACEMENT_POLICY_NAME".to_string(),
        "TIDB_TABLE_MODE".to_string(),
        "TIDB_AFFINITY".to_string(),
    ];
    let mut rows = Vec::new();
    // TiDB sorts schemas by name, so `INFORMATION_SCHEMA` comes first.
    for (name, offset) in INFO_SCHEMA_TABLE_IDS {
        rows.push(vec![
            bytes("def"),
            bytes("INFORMATION_SCHEMA"),
            bytes(name),
            bytes("SYSTEM VIEW"),
            bytes("InnoDB"),
            Datum::I64(10),
            bytes("Compact"),
            Datum::I64(0),
            Datum::I64(0),
            Datum::I64(0),
            Datum::I64(0),
            Datum::I64(0),
            Datum::I64(0),
            Datum::Null,
            Datum::Null,
            Datum::Null,
            Datum::Null,
            bytes("utf8mb4_bin"),
            Datum::Null,
            bytes(""),
            bytes(""),
            Datum::I64(INFO_SCHEMA_DB_ID + offset),
            Datum::Null,
            bytes("NONCLUSTERED"),
            Datum::Null,
            bytes("Normal"),
            Datum::Null,
        ]);
    }
    for_each_table(is, |db, table| {
        let tidb_table_id = Datum::I64(table.id);
        let pk_type = if table.pk_is_clustered() {
            "CLUSTERED"
        } else {
            "NONCLUSTERED"
        };
        if table.is_view() {
            rows.push(vec![
                bytes("def"),
                bytes(db),
                bytes(table.name.o()),
                bytes("VIEW"),
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                bytes(if table.comment.is_empty() {
                    "VIEW"
                } else {
                    &table.comment
                }),
                tidb_table_id,
                Datum::Null,
                bytes(pk_type),
                Datum::Null,
                Datum::Null,
                Datum::Null,
            ]);
            return;
        }
        let table_type = if table.is_sequence() {
            "SEQUENCE"
        } else {
            "BASE TABLE"
        };
        let mut options = Vec::new();
        if table.partition.is_some() {
            options.push("partitioned");
        }
        if table.cached_table {
            options.push("cached=on");
        }
        let create_options = options.join(",");
        let table_stats = is.stats().and_then(|h| h.table(db, table.name.o()));
        let (row_count, avg_row_length, data_length, index_length) =
            estimate_row_lengths(table, table_stats.as_ref());
        rows.push(vec![
            bytes("def"),
            bytes(db),
            bytes(table.name.o()),
            bytes(table_type),
            bytes("InnoDB"),
            Datum::I64(10),
            bytes("Compact"),
            Datum::I64(row_count as i64),
            Datum::I64(avg_row_length as i64),
            Datum::I64(data_length as i64),
            Datum::I64(0),
            Datum::I64(index_length as i64),
            Datum::I64(0),
            Datum::Null,
            Datum::Null,
            Datum::Null,
            Datum::Null,
            bytes(if table.collate.is_empty() {
                "utf8mb4_bin"
            } else {
                &table.collate
            }),
            Datum::Null,
            bytes(&create_options),
            bytes(&table.comment),
            tidb_table_id,
            sharding_info(table, db),
            bytes(pk_type),
            Datum::Null,
            bytes("Normal"),
            table_affinity_datum(table),
        ]);
    });
    (schema, rows)
}

/// `information_schema.tables/partitions.TIDB_AFFINITY`: the stored option or
/// NULL when the table has none.
fn table_affinity_datum(table: &TableInfo) -> Datum {
    if table.has_affinity() {
        Datum::Bytes(table.affinity.clone().into_bytes())
    } else {
        Datum::Null
    }
}

fn columns(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec![
        "TABLE_CATALOG".to_string(),
        "TABLE_SCHEMA".to_string(),
        "TABLE_NAME".to_string(),
        "COLUMN_NAME".to_string(),
        "ORDINAL_POSITION".to_string(),
        "COLUMN_DEFAULT".to_string(),
        "IS_NULLABLE".to_string(),
        "DATA_TYPE".to_string(),
        "CHARACTER_MAXIMUM_LENGTH".to_string(),
        "CHARACTER_OCTET_LENGTH".to_string(),
        "NUMERIC_PRECISION".to_string(),
        "NUMERIC_SCALE".to_string(),
        "DATETIME_PRECISION".to_string(),
        "CHARACTER_SET_NAME".to_string(),
        "COLLATION_NAME".to_string(),
        "COLUMN_TYPE".to_string(),
        "COLUMN_KEY".to_string(),
        "EXTRA".to_string(),
        "PRIVILEGES".to_string(),
        "COLUMN_COMMENT".to_string(),
        "GENERATION_EXPRESSION".to_string(),
    ];
    let mut rows = Vec::new();
    for_each_table(is, |db, table| {
        for (i, col) in table.columns.iter().enumerate() {
            // Hidden expression-index columns are internal.
            if col.hidden {
                continue;
            }
            let ft = &col.field_type;
            let type_name = ft.type_name();
            let (char_max, char_oct) = column_char_lengths(ft);
            let (numeric_precision, numeric_scale) = column_numeric(ft);
            let datetime_precision = if matches!(
                ft.tp,
                sealdb_types::TYPE_DATETIME
                    | sealdb_types::TYPE_TIMESTAMP
                    | sealdb_types::TYPE_DURATION
            ) {
                Datum::I64(ft.decimal.max(0) as i64)
            } else {
                Datum::Null
            };
            let (charset, collation) = if ft.is_character_type() && ft.charset != "binary" {
                (bytes(&ft.charset), bytes(&ft.collate))
            } else {
                (Datum::Null, Datum::Null)
            };
            let nullable = if ft.flag & sealdb_types::NOT_NULL_FLAG == 0 {
                "YES"
            } else {
                "NO"
            };
            let default = match &col.default_expr {
                Some(expr) => {
                    let mut text = default_display(expr);
                    // A literal TIMESTAMP default is stored as a UTC instant;
                    // `COLUMN_DEFAULT` reports its wall clock in the session
                    // time zone, matching TiDB.
                    if ft.tp == sealdb_types::TYPE_TIMESTAMP
                        && !col.default_is_expr
                        && let Some(origin) = col.origin_default_expr.as_deref()
                        && let Ok(time) = sealdb_types::parse_datetime_literal(origin.trim())
                        && let Ok(local) = sealdb_expression::utc_to_session_local(time)
                    {
                        text = local.to_string();
                    }
                    Datum::Bytes(text.into_bytes())
                }
                None => Datum::Null,
            };
            let mut extra = String::new();
            if col.auto_increment {
                extra.push_str("auto_increment");
            }
            // TiDB `DEFAULT_GENERATED` marks an expression default (parenthesized
            // in the DDL) and every `ON UPDATE` clause.
            let expression_default = col.default_is_expr
                || col
                    .default_expr
                    .as_deref()
                    .is_some_and(|expr| expr.trim_start().starts_with('('));
            if expression_default || col.on_update_expr.is_some() {
                extra.push_str("DEFAULT_GENERATED");
            }
            if let Some(on_update) = &col.on_update_expr {
                if !extra.is_empty() {
                    extra.push(' ');
                }
                extra.push_str("on update ");
                extra.push_str(on_update);
            }
            if col.generated_expr.is_some() {
                if !extra.is_empty() {
                    extra.push(' ');
                }
                extra.push_str(if col.generated_stored {
                    "STORED GENERATED"
                } else {
                    "VIRTUAL GENERATED"
                });
            }
            rows.push(vec![
                bytes("def"),
                bytes(db),
                bytes(table.name.o()),
                bytes(col.name.o()),
                Datum::I64((i + 1) as i64),
                default,
                bytes(nullable),
                bytes(column_data_type(ft)),
                char_max,
                char_oct,
                numeric_precision,
                numeric_scale,
                datetime_precision,
                charset,
                collation,
                bytes(&type_name),
                bytes(column_key(table, col.name.o())),
                bytes(&extra),
                // `PRIVILEGES` is per-session state: the executor fills it in
                // (and hides rows when the session holds no column privilege).
                bytes(""),
                bytes(col.comment.as_deref().unwrap_or("")),
                bytes(col.generated_expr.as_deref().unwrap_or("")),
            ]);
        }
    });
    (schema, rows)
}

/// `COLUMN_DEFAULT` spelling: a quoted literal is shown by its value (TiDB
/// stores literal defaults as values, expression defaults bare).
fn default_display(text: &str) -> String {
    let t = text.trim();
    if t.len() > 3 && (t.starts_with("b'") || t.starts_with("B'")) && t.ends_with('\'') {
        return format!("b'{}'", &t[2..t.len() - 1]);
    }
    let unquote = |q: char| t.len() >= 2 && t.starts_with(q) && t.ends_with(q);
    if unquote('\'') {
        return t[1..t.len() - 1].replace("''", "'");
    }
    if unquote('"') {
        return t[1..t.len() - 1].replace("\"\"", "\"");
    }
    t.to_string()
}

/// TiDB `TypeToStr`: the base type name `information_schema.columns.DATA_TYPE`
/// reports (no length/charset decorations).
fn column_data_type(ft: &sealdb_types::FieldType) -> &'static str {
    use sealdb_types::*;
    match ft.tp {
        TYPE_TINY => "tinyint",
        TYPE_SHORT => "smallint",
        TYPE_INT24 => "mediumint",
        TYPE_LONG => "int",
        TYPE_LONG_LONG => "bigint",
        TYPE_FLOAT => "float",
        TYPE_DOUBLE => "double",
        TYPE_NEW_DECIMAL | TYPE_DECIMAL => "decimal",
        TYPE_BIT => "bit",
        TYPE_YEAR => "year",
        TYPE_DATE => "date",
        TYPE_DATETIME => "datetime",
        TYPE_TIMESTAMP => "timestamp",
        TYPE_DURATION => "time",
        TYPE_JSON => "json",
        TYPE_ENUM => "enum",
        TYPE_SET => "set",
        TYPE_STRING => {
            if ft.charset == "binary" {
                "binary"
            } else {
                "char"
            }
        }
        TYPE_VARCHAR | TYPE_VAR_STRING => {
            if ft.charset == "binary" {
                "varbinary"
            } else {
                "varchar"
            }
        }
        TYPE_BLOB => {
            if ft.charset == "binary" {
                "blob"
            } else {
                "text"
            }
        }
        TYPE_TINY_BLOB => {
            if ft.charset == "binary" {
                "tinyblob"
            } else {
                "tinytext"
            }
        }
        TYPE_MEDIUM_BLOB => {
            if ft.charset == "binary" {
                "mediumblob"
            } else {
                "mediumtext"
            }
        }
        TYPE_LONG_BLOB => {
            if ft.charset == "binary" {
                "longblob"
            } else {
                "longtext"
            }
        }
        _ => "varchar",
    }
}

/// TiDB `CHARACTER_MAXIMUM_LENGTH` / `CHARACTER_OCTET_LENGTH` (NULL for
/// non-character columns; `ENUM`/`SET` use the declared members).
fn column_char_lengths(ft: &sealdb_types::FieldType) -> (Datum, Datum) {
    use sealdb_types::*;
    if !ft.is_character_type() {
        return (Datum::Null, Datum::Null);
    }
    let chars = match ft.tp {
        TYPE_ENUM => ft
            .elems
            .as_deref()
            .map(|elems| elems.iter().map(|e| e.chars().count()).max().unwrap_or(0))
            .unwrap_or(0),
        TYPE_SET => {
            let elems = ft.elems.as_deref().unwrap_or(&[]);
            let total: usize = elems.iter().map(|e| e.chars().count()).sum();
            total + elems.len().saturating_sub(1)
        }
        _ => {
            if ft.flen >= 0 {
                ft.flen as usize
            } else {
                // TEXT/BLOB sizes TiDB derives from the storage class.
                match ft.tp {
                    TYPE_TINY_BLOB => 255,
                    TYPE_MEDIUM_BLOB => 16_777_215,
                    TYPE_LONG_BLOB => 4_294_967_295,
                    _ => 65_535,
                }
            }
        }
    };
    let maxlen = match ft.charset.as_str() {
        "utf8mb4" => 4,
        "utf8" | "utf8mb3" => 3,
        _ => 1,
    };
    (
        Datum::I64(chars as i64),
        Datum::I64((chars * maxlen) as i64),
    )
}

/// TiDB `NUMERIC_PRECISION` / `NUMERIC_SCALE` (NULL for non-numeric columns).
fn column_numeric(ft: &sealdb_types::FieldType) -> (Datum, Datum) {
    use sealdb_types::*;
    if !matches!(
        ft.tp,
        TYPE_TINY
            | TYPE_SHORT
            | TYPE_INT24
            | TYPE_LONG
            | TYPE_LONG_LONG
            | TYPE_FLOAT
            | TYPE_DOUBLE
            | TYPE_NEW_DECIMAL
            | TYPE_DECIMAL
            | TYPE_BIT
            | TYPE_YEAR
    ) {
        return (Datum::Null, Datum::Null);
    }
    let default_flen = match ft.tp {
        TYPE_TINY => 3,
        TYPE_SHORT => 5,
        TYPE_INT24 => 8,
        TYPE_LONG => 10,
        TYPE_LONG_LONG => 20,
        TYPE_FLOAT => 12,
        TYPE_DOUBLE => 22,
        TYPE_NEW_DECIMAL | TYPE_DECIMAL => 10,
        TYPE_BIT => 1,
        TYPE_YEAR => 4,
        _ => -1,
    };
    let flen = if ft.flen >= 0 { ft.flen } else { default_flen };
    let scale = if matches!(ft.tp, TYPE_NEW_DECIMAL | TYPE_DECIMAL) {
        ft.decimal.max(0)
    } else {
        0
    };
    (Datum::I64(flen as i64), Datum::I64(scale as i64))
}

fn statistics(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec![
        "TABLE_CATALOG".to_string(),
        "TABLE_SCHEMA".to_string(),
        "TABLE_NAME".to_string(),
        "NON_UNIQUE".to_string(),
        "INDEX_SCHEMA".to_string(),
        "INDEX_NAME".to_string(),
        "SEQ_IN_INDEX".to_string(),
        "COLUMN_NAME".to_string(),
        "COLLATION".to_string(),
        "CARDINALITY".to_string(),
        "SUB_PART".to_string(),
        "PACKED".to_string(),
        "NULLABLE".to_string(),
        "INDEX_TYPE".to_string(),
        "COMMENT".to_string(),
        "INDEX_COMMENT".to_string(),
        "IS_VISIBLE".to_string(),
        "Expression".to_string(),
    ];
    let mut rows = Vec::new();
    for_each_table(is, |db, table| {
        for idx in &table.indices {
            for (seq, col) in idx.columns.iter().enumerate() {
                // An expression key part reports COLUMN_NAME NULL and its
                // generating expression instead (MySQL 8 / TiDB `Expression`).
                let (column_name, expression) = match table
                    .columns
                    .iter()
                    .find(|c| c.hidden && c.name.o().eq_ignore_ascii_case(col.name.o()))
                {
                    Some(hidden) => (
                        Datum::Null,
                        bytes(hidden.generated_expr.as_deref().unwrap_or_default()),
                    ),
                    None => (bytes(col.name.o()), Datum::Null),
                };
                rows.push(vec![
                    bytes("def"),
                    bytes(db),
                    bytes(table.name.o()),
                    bytes(if idx.unique || idx.primary { "0" } else { "1" }),
                    bytes(db),
                    bytes(idx.name.o()),
                    Datum::I64((seq + 1) as i64),
                    column_name,
                    bytes("A"),
                    // TiDB reports the index histogram's row count (0 when the
                    // table has never been analyzed) rather than NULL.
                    Datum::I64(0),
                    if col.length > 0 {
                        Datum::I64(col.length as i64)
                    } else {
                        Datum::Null
                    },
                    Datum::Null,
                    bytes("YES"),
                    bytes("BTREE"),
                    bytes(""),
                    bytes(&idx.comment),
                    bytes(if idx.invisible { "NO" } else { "YES" }),
                    expression,
                ]);
            }
        }
    });
    (schema, rows)
}

/// TiDB `information_schema.TIDB_INDEX_USAGE`: one row per index with its
/// runtime usage counters. Usage stats are not collected, so an index reports
/// zero queries/requests/rows and no access-time buckets.
fn tidb_index_usage(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec![
        "TABLE_SCHEMA".to_string(),
        "TABLE_NAME".to_string(),
        "INDEX_NAME".to_string(),
        "QUERY_TOTAL".to_string(),
        "KV_REQ_TOTAL".to_string(),
        "ROWS_ACCESS_TOTAL".to_string(),
        "PERCENTAGE_ACCESS_0".to_string(),
        "PERCENTAGE_ACCESS_0_1".to_string(),
        "PERCENTAGE_ACCESS_1_10".to_string(),
        "PERCENTAGE_ACCESS_10_20".to_string(),
        "PERCENTAGE_ACCESS_20_50".to_string(),
        "PERCENTAGE_ACCESS_50_100".to_string(),
        "PERCENTAGE_ACCESS_100".to_string(),
        "LAST_ACCESS_TIME".to_string(),
    ];
    let mut rows = Vec::new();
    for_each_table(is, |db, table| {
        for idx in &table.indices {
            // An integer primary key is the row handle, not an index.
            if idx.primary && table.pk_is_handle {
                continue;
            }
            let mut row = vec![bytes(db), bytes(table.name.o()), bytes(idx.name.o())];
            // QUERY_TOTAL, KV_REQ_TOTAL, ROWS_ACCESS_TOTAL and the seven
            // access-percentage buckets)
            row.extend((0..10).map(|_| Datum::I64(0)));
            row.push(Datum::Null);
            rows.push(row);
        }
    });
    (schema, rows)
}

/// TiDB `information_schema.tidb_indexes`: `statistics` plus the index id,
/// visibility, clustered flag and (for expression key parts) the generating
/// expression with `COLUMN_NAME` NULL.
fn tidb_indexes(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec![
        "TABLE_SCHEMA".to_string(),
        "TABLE_NAME".to_string(),
        "NON_UNIQUE".to_string(),
        "KEY_NAME".to_string(),
        "SEQ_IN_INDEX".to_string(),
        "COLUMN_NAME".to_string(),
        "SUB_PART".to_string(),
        "INDEX_COMMENT".to_string(),
        "Expression".to_string(),
        "INDEX_ID".to_string(),
        "IS_VISIBLE".to_string(),
        "CLUSTERED".to_string(),
        "IS_GLOBAL".to_string(),
        "PREDICATE".to_string(),
    ];
    let mut rows = Vec::new();
    for_each_table(is, |db, table| {
        // TiDB emits a synthetic PRIMARY row for an integer row handle (it is
        // not an index, so it carries id 0 and comes before the real indexes).
        if table.pk_is_handle
            && let Some(pk) = table.indices.iter().find(|idx| idx.primary)
        {
            for (seq, col) in pk.columns.iter().enumerate() {
                rows.push(vec![
                    bytes(db),
                    bytes(table.name.o()),
                    Datum::I64(0),
                    bytes("PRIMARY"),
                    Datum::I64((seq + 1) as i64),
                    bytes(col.name.o()),
                    Datum::Null,
                    bytes(""),
                    Datum::Null,
                    Datum::I64(0),
                    bytes("YES"),
                    bytes("YES"),
                    Datum::I64(0),
                    Datum::Null,
                ]);
            }
        }
        for idx in &table.indices {
            if idx.primary && table.pk_is_handle {
                continue;
            }
            let clustered = idx.primary && table.pk_is_clustered();
            for (seq, col) in idx.columns.iter().enumerate() {
                let (column_name, expression) = match table
                    .columns
                    .iter()
                    .find(|c| c.hidden && c.name.o().eq_ignore_ascii_case(col.name.o()))
                {
                    Some(hidden) => (
                        Datum::Null,
                        bytes(hidden.generated_expr.as_deref().unwrap_or_default()),
                    ),
                    None => (bytes(col.name.o()), Datum::Null),
                };
                rows.push(vec![
                    bytes(db),
                    bytes(table.name.o()),
                    Datum::I64(if idx.unique || idx.primary { 0 } else { 1 }),
                    bytes(idx.name.o()),
                    Datum::I64((seq + 1) as i64),
                    column_name,
                    if col.length > 0 {
                        Datum::I64(col.length as i64)
                    } else {
                        Datum::Null
                    },
                    bytes(""),
                    expression,
                    // TiDB `IndexInfo.ID`: an integer row handle has none (0).
                    Datum::I64(idx.id),
                    bytes(if idx.invisible { "NO" } else { "YES" }),
                    bytes(if clustered { "YES" } else { "NO" }),
                    // TiDB `IndexInfo.Global`: only a `GLOBAL` index reports 1.
                    Datum::I64(if idx.global { 1 } else { 0 }),
                    idx.where_clause
                        .as_ref()
                        .map_or(Datum::Null, |predicate| bytes(predicate)),
                ]);
            }
        }
    });
    (schema, rows)
}

fn key_column_usage(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec![
        "CONSTRAINT_CATALOG".to_string(),
        "CONSTRAINT_SCHEMA".to_string(),
        "CONSTRAINT_NAME".to_string(),
        "TABLE_CATALOG".to_string(),
        "TABLE_SCHEMA".to_string(),
        "TABLE_NAME".to_string(),
        "COLUMN_NAME".to_string(),
        "ORDINAL_POSITION".to_string(),
        "POSITION_IN_UNIQUE_CONSTRAINT".to_string(),
        "REFERENCED_TABLE_SCHEMA".to_string(),
        "REFERENCED_TABLE_NAME".to_string(),
        "REFERENCED_COLUMN_NAME".to_string(),
    ];
    let mut rows = Vec::new();
    for_each_table(is, |db, table| {
        // TiDB `table.PKIsHandle`: an integer PRIMARY KEY is the row handle and
        // is not in `TableInfo.Indices`; KCU reports it with position 1.
        if table.pk_is_handle
            && let Some(pk) = table.indices.iter().find(|idx| idx.primary)
            && let Some(col) = pk.columns.first()
        {
            rows.push(vec![
                bytes("def"),
                bytes(db),
                bytes(constraint_name(pk)),
                bytes("def"),
                bytes(db),
                bytes(table.name.o()),
                bytes(col.name.o()),
                Datum::I64(1),
                Datum::I64(1),
                Datum::Null,
                Datum::Null,
                Datum::Null,
            ]);
        }
        for idx in table.indices.iter().filter(|idx| idx.unique || idx.primary) {
            if table.pk_is_handle && idx.primary {
                continue;
            }
            for (seq, col) in idx.columns.iter().enumerate() {
                if table
                    .columns
                    .iter()
                    .find(|c| c.name.l() == col.name.l())
                    .is_some_and(|c| c.hidden)
                {
                    continue;
                }
                rows.push(vec![
                    bytes("def"),
                    bytes(db),
                    bytes(constraint_name(idx)),
                    bytes("def"),
                    bytes(db),
                    bytes(table.name.o()),
                    bytes(col.name.o()),
                    Datum::I64((seq + 1) as i64),
                    // TiDB leaves POSITION_IN_UNIQUE_CONSTRAINT NULL for
                    // unique/primary key columns (only handle PK and FK
                    // references report 1).
                    Datum::Null,
                    Datum::Null,
                    Datum::Null,
                    Datum::Null,
                ]);
            }
        }
        // Foreign keys are `KEY_COLUMN_USAGE` rows of their own: the local
        // column maps to the referenced column at the same ordinal.
        for fk in &table.foreign_keys {
            let ref_schema = fk.ref_schema.as_deref().unwrap_or(db);
            // `REFERENCES t` with no column list pairs with the referenced
            // table's PRIMARY KEY.
            let pk_cols: Vec<String> = if fk.ref_cols.is_empty() {
                is.table_by_name(ref_schema, &fk.ref_table)
                    .and_then(|parent| parent.indices.iter().find(|idx| idx.primary))
                    .map(|idx| idx.columns.iter().map(|c| c.name.o().to_string()).collect())
                    .unwrap_or_default()
            } else {
                fk.ref_cols.clone()
            };
            for (seq, col) in fk.cols.iter().enumerate() {
                let ref_col = pk_cols.get(seq).map(|c| c.as_str()).unwrap_or_default();
                rows.push(vec![
                    bytes("def"),
                    bytes(db),
                    bytes(&fk.name),
                    bytes("def"),
                    bytes(db),
                    bytes(table.name.o()),
                    bytes(col),
                    Datum::I64((seq + 1) as i64),
                    Datum::I64(1),
                    bytes(ref_schema),
                    bytes(&fk.ref_table),
                    bytes(ref_col),
                ]);
            }
        }
    });
    (schema, rows)
}

fn table_constraints(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec![
        "CONSTRAINT_CATALOG".to_string(),
        "CONSTRAINT_SCHEMA".to_string(),
        "CONSTRAINT_NAME".to_string(),
        "TABLE_SCHEMA".to_string(),
        "TABLE_NAME".to_string(),
        "CONSTRAINT_TYPE".to_string(),
    ];
    let mut rows = Vec::new();
    for_each_table(is, |db, table| {
        for idx in table.indices.iter().filter(|idx| idx.unique || idx.primary) {
            rows.push(vec![
                bytes("def"),
                bytes(db),
                bytes(constraint_name(idx)),
                bytes(db),
                bytes(table.name.o()),
                bytes(if idx.primary { "PRIMARY KEY" } else { "UNIQUE" }),
            ]);
        }
        // Foreign keys are listed under their constraint name, after the
        // unique/primary keys (TiDB `tableConstraints`).
        for fk in &table.foreign_keys {
            rows.push(vec![
                bytes("def"),
                bytes(db),
                bytes(&fk.name),
                bytes(db),
                bytes(table.name.o()),
                bytes("FOREIGN KEY"),
            ]);
        }
    });
    (schema, rows)
}

/// TiDB `REFERENTIAL_CONSTRAINTS`: one row per foreign key, with the
/// referenced unique key resolved through the parent table's indexes.
fn referential_constraints(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec![
        "CONSTRAINT_CATALOG".to_string(),
        "CONSTRAINT_SCHEMA".to_string(),
        "CONSTRAINT_NAME".to_string(),
        "UNIQUE_CONSTRAINT_CATALOG".to_string(),
        "UNIQUE_CONSTRAINT_SCHEMA".to_string(),
        "UNIQUE_CONSTRAINT_NAME".to_string(),
        "MATCH_OPTION".to_string(),
        "UPDATE_RULE".to_string(),
        "DELETE_RULE".to_string(),
        "TABLE_NAME".to_string(),
        "REFERENCED_TABLE_NAME".to_string(),
    ];
    let mut rows = Vec::new();
    for_each_table(is, |db, table| {
        for fk in &table.foreign_keys {
            let ref_db = fk.ref_schema.as_deref().unwrap_or(db);
            let ref_cols: Vec<String> =
                if fk.ref_cols.is_empty() {
                    is.table_by_name(ref_db, &fk.ref_table)
                        .and_then(|parent| {
                            parent.indices.iter().find(|idx| idx.primary).map(|idx| {
                                idx.columns.iter().map(|c| c.name.o().to_string()).collect()
                            })
                        })
                        .unwrap_or_default()
                } else {
                    fk.ref_cols.clone()
                };
            let unique_name = is
                .table_by_name(ref_db, &fk.ref_table)
                .and_then(|parent| {
                    parent
                        .indices
                        .iter()
                        .find(|idx| {
                            idx.unique
                                && idx.columns.len() == ref_cols.len()
                                && idx
                                    .columns
                                    .iter()
                                    .zip(&ref_cols)
                                    .all(|(c, name)| c.name.o().eq_ignore_ascii_case(name))
                        })
                        .map(|idx| {
                            if idx.primary {
                                "PRIMARY".to_string()
                            } else {
                                idx.name.o().to_string()
                            }
                        })
                })
                .unwrap_or_else(|| "PRIMARY".to_string());
            let rule = |cascade: bool, set_null: bool, restrict: bool| {
                if cascade {
                    "CASCADE".to_string()
                } else if set_null {
                    "SET NULL".to_string()
                } else if restrict {
                    "RESTRICT".to_string()
                } else {
                    "NO ACTION".to_string()
                }
            };
            rows.push(vec![
                bytes("def"),
                bytes(db),
                bytes(&fk.name),
                bytes("def"),
                bytes(ref_db),
                bytes(&unique_name),
                bytes("NONE"),
                bytes(&rule(
                    fk.on_update_cascade,
                    fk.on_update_set_null,
                    fk.on_update_restrict,
                )),
                bytes(&rule(
                    fk.on_delete_cascade,
                    fk.on_delete_set_null,
                    fk.on_delete_restrict,
                )),
                bytes(table.name.o()),
                bytes(&fk.ref_table),
            ]);
        }
    });
    (schema, rows)
}

/// TiDB `CHECK_CONSTRAINTS`: the stored expression is rendered inside the
/// extra parentheses TiDB keeps around a CHECK body.
fn check_constraints(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec![
        "CONSTRAINT_CATALOG".to_string(),
        "CONSTRAINT_SCHEMA".to_string(),
        "CONSTRAINT_NAME".to_string(),
        "CHECK_CLAUSE".to_string(),
    ];
    let mut rows = Vec::new();
    for_each_table(is, |db, table| {
        for check in &table.checks {
            rows.push(vec![
                bytes("def"),
                bytes(db),
                bytes(&check.name),
                bytes(&format!("({})", check.expr)),
            ]);
        }
    });
    (schema, rows)
}

/// TiDB `TIDB_CHECK_CONSTRAINTS`: `CHECK_CONSTRAINTS` plus the owning table.
fn tidb_check_constraints(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec![
        "CONSTRAINT_SCHEMA".to_string(),
        "CONSTRAINT_NAME".to_string(),
        "CHECK_CLAUSE".to_string(),
        "TABLE_NAME".to_string(),
    ];
    let mut rows = Vec::new();
    for_each_table(is, |db, table| {
        for check in &table.checks {
            rows.push(vec![
                bytes(db),
                bytes(&check.name),
                bytes(&format!("({})", check.expr)),
                bytes(table.name.o()),
            ]);
        }
    });
    (schema, rows)
}

fn partitions(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    // TiDB `partitionsCols` (28 columns, SUBPARTITION_* included as NULL —
    // SealDB has no subpartitioning yet).
    let schema = vec![
        "TABLE_CATALOG".to_string(),
        "TABLE_SCHEMA".to_string(),
        "TABLE_NAME".to_string(),
        "PARTITION_NAME".to_string(),
        "SUBPARTITION_NAME".to_string(),
        "PARTITION_ORDINAL_POSITION".to_string(),
        "SUBPARTITION_ORDINAL_POSITION".to_string(),
        "PARTITION_METHOD".to_string(),
        "SUBPARTITION_METHOD".to_string(),
        "PARTITION_EXPRESSION".to_string(),
        "SUBPARTITION_EXPRESSION".to_string(),
        "PARTITION_DESCRIPTION".to_string(),
        "TABLE_ROWS".to_string(),
        "AVG_ROW_LENGTH".to_string(),
        "DATA_LENGTH".to_string(),
        "MAX_DATA_LENGTH".to_string(),
        "INDEX_LENGTH".to_string(),
        "DATA_FREE".to_string(),
        "CREATE_TIME".to_string(),
        "UPDATE_TIME".to_string(),
        "CHECK_TIME".to_string(),
        "CHECKSUM".to_string(),
        "PARTITION_COMMENT".to_string(),
        "NODEGROUP".to_string(),
        "TABLESPACE_NAME".to_string(),
        "TIDB_PARTITION_ID".to_string(),
        "TIDB_PLACEMENT_POLICY_NAME".to_string(),
        "TIDB_AFFINITY".to_string(),
    ];
    let mut rows = Vec::new();
    for_each_table(is, |db, table| {
        let affinity = table_affinity_datum(table);
        let Some(part) = &table.partition else {
            // MySQL/TiDB list one row for a non-partitioned table (or view)
            // with the partition columns NULL.
            let (row_count, avg_row_length, data_length, index_length) = if table.is_view() {
                (0, 0, 0, 0)
            } else {
                let table_stats = is.stats().and_then(|h| h.table(db, table.name.o()));
                estimate_row_lengths(table, table_stats.as_ref())
            };
            rows.push(vec![
                bytes("def"),
                bytes(db),
                bytes(table.name.o()),
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::I64(row_count as i64),
                Datum::I64(avg_row_length as i64),
                Datum::I64(data_length as i64),
                Datum::Null,
                Datum::I64(index_length as i64),
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                bytes(""),
                Datum::Null,
                Datum::Null,
                Datum::I64(table.id),
                Datum::Null,
                affinity,
            ]);
            return;
        };
        let method = match (part.tp, part.range_columns) {
            (PartitionType::Range, true) => "RANGE COLUMNS",
            (PartitionType::Range, false) => "RANGE",
            (PartitionType::Hash, _) => "HASH",
            (PartitionType::List, true) => "LIST COLUMNS",
            (PartitionType::List, false) => "LIST",
            (PartitionType::Key, _) => "KEY",
        };
        // TiDB reports the partitioning expression of a COLUMNS partition as a
        // backticked column list (`` `a`,`b` ``) and a plain column key as a
        // backticked identifier too; expression partitions keep the stored text.
        let expression = if part.columns.len() > 1 {
            // Multi-column KEY (`PARTITION BY KEY (a, b)`) prints the
            // backticked column list.
            part.columns
                .iter()
                .map(|c| format!("`{}`", c.o()))
                .collect::<Vec<_>>()
                .join(",")
        } else if part.range_columns {
            part.columns
                .iter()
                .map(|c| format!("`{}`", c.o()))
                .collect::<Vec<_>>()
                .join(",")
        } else {
            let trimmed = part.expr.trim();
            if !trimmed.is_empty()
                && trimmed
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$'))
            {
                format!("`{trimmed}`")
            } else {
                part.expr.clone()
            }
        };
        let table_stats = is.stats().and_then(|h| h.table(db, table.name.o()));
        for (i, def) in part.definitions.iter().enumerate() {
            let desc = if def.in_values.is_empty() {
                def.less_than.join(",")
            } else {
                format_list_partition_description(&def.in_values, part.range_columns)
            };
            let (row_count, avg_row_length, data_length, index_length) =
                estimate_partition_row_lengths(table, table_stats.as_ref(), def.id);
            rows.push(vec![
                bytes("def"),
                bytes(db),
                bytes(table.name.o()),
                bytes(def.name.o()),
                Datum::Null,
                Datum::I64((i + 1) as i64),
                Datum::Null,
                bytes(method),
                Datum::Null,
                bytes(&expression),
                Datum::Null,
                if desc.is_empty() {
                    Datum::Null
                } else {
                    bytes(&desc)
                },
                Datum::I64(row_count as i64),
                Datum::I64(avg_row_length as i64),
                Datum::I64(data_length as i64),
                Datum::Null,
                Datum::I64(index_length as i64),
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                Datum::Null,
                bytes(""),
                Datum::Null,
                Datum::Null,
                Datum::I64(def.id),
                Datum::Null,
                table_affinity_datum(table),
            ]);
        }
    });
    (schema, rows)
}

/// TiDB `StatsTableRowCache.GetDataAndIndexLength`: fixed-length columns charge
/// `row_count * StorageLength`, variable-length columns charge the analyzed
/// `tot_col_size`. Index length sums the key parts' column lengths; a GLOBAL
/// index is charged at the table level and normal indexes at partition level.
fn data_and_index_length(
    info: &TableInfo,
    stats: Option<&sealdb_statistics::table::Table>,
    physical_id: i64,
    row_count: u64,
) -> (u64, u64) {
    let partitioned = info.partition.as_ref().is_some_and(|part| part.enable);
    let mut column_length = Vec::with_capacity(info.columns.len());
    let mut data_length = 0u64;
    for col in &info.columns {
        let length = match col.field_type.storage_length() {
            Some(len) => row_count.saturating_mul(len),
            None => match stats.and_then(|s| s.column(col.name.o())) {
                Some(col_stats) if partitioned && physical_id != info.id => col_stats
                    .part_tot_col_size
                    .iter()
                    .find(|(id, _)| *id == physical_id)
                    .map(|(_, size)| *size)
                    .unwrap_or(0),
                Some(col_stats) => col_stats.tot_col_size,
                None => 0,
            },
        };
        data_length += length;
        column_length.push(length);
    }
    let mut index_length = 0u64;
    for index in &info.indices {
        // TiDB `BuildTableInfo` omits a clustered integer handle primary key
        // from `TableInfo.Indices`; SealDB keeps it there for introspection.
        if index.primary && info.pk_is_handle {
            continue;
        }
        if partitioned {
            // TiDB: GLOBAL indexes are charged once at table level, the rest
            // per partition.
            if index.global && info.id != physical_id {
                continue;
            }
            if !index.global && info.id == physical_id {
                continue;
            }
        }
        for part in &index.columns {
            if part.length > 0 {
                index_length += row_count.saturating_mul(part.length as u64);
            } else if let Some(pos) = info
                .columns
                .iter()
                .position(|c| c.name.o().eq_ignore_ascii_case(part.name.o()))
            {
                index_length += column_length[pos];
            }
        }
    }
    (data_length, index_length)
}

/// TiDB `StatsTableRowCache.EstimateDataLength` for `information_schema.tables`:
/// a partitioned table's rows and data live under its partitions, while GLOBAL
/// indexes are charged at the table level.
pub fn estimate_row_lengths(
    info: &TableInfo,
    stats: Option<&sealdb_statistics::table::Table>,
) -> (u64, u64, u64, u64) {
    let mut row_count = stats.map(|s| s.count).unwrap_or(0);
    let (mut data_length, mut index_length) =
        data_and_index_length(info, stats, info.id, row_count);
    if let Some(part) = info.partition.as_ref().filter(|part| part.enable) {
        row_count = 0;
        data_length = 0;
        for def in &part.definitions {
            let part_rows = stats
                .and_then(|s| {
                    s.part_counts
                        .iter()
                        .find(|(id, _)| *id == def.id)
                        .map(|(_, count)| *count)
                })
                .unwrap_or(0);
            let (part_data, part_index) = data_and_index_length(info, stats, def.id, part_rows);
            row_count += part_rows;
            data_length += part_data;
            index_length += part_index;
        }
    }
    if info.is_sequence() {
        row_count = 1;
    }
    let avg_row_length = data_length.checked_div(row_count).unwrap_or(0);
    (row_count, avg_row_length, data_length, index_length)
}

/// One partition's `TABLE_ROWS` / `AVG_ROW_LENGTH` / `DATA_LENGTH` /
/// `INDEX_LENGTH` (TiDB `infoschema/tables.go` partition branch).
fn estimate_partition_row_lengths(
    info: &TableInfo,
    stats: Option<&sealdb_statistics::table::Table>,
    physical_id: i64,
) -> (u64, u64, u64, u64) {
    let row_count = stats
        .and_then(|s| {
            s.part_counts
                .iter()
                .find(|(id, _)| *id == physical_id)
                .map(|(_, count)| *count)
        })
        .unwrap_or(0);
    let (data_length, index_length) = data_and_index_length(info, stats, physical_id, row_count);
    let avg_row_length = data_length.checked_div(row_count).unwrap_or(0);
    (row_count, avg_row_length, data_length, index_length)
}

/// `INFORMATION_SCHEMA.VARIABLES_INFO` rows. `current` resolves the live
/// GLOBAL value (a `SET GLOBAL` override), falling back to the default.
pub fn variables_info(current: &dyn Fn(&str) -> Option<String>) -> (Vec<String>, Vec<Vec<Datum>>) {
    // name, scope, default, min, max, possible values, is_noop
    type VariableInfoRow = (
        &'static str,
        &'static str,
        &'static str,
        Option<&'static str>,
        Option<&'static str>,
        Option<&'static str>,
        &'static str,
    );
    const VARIABLES: &[VariableInfoRow] = &[
        (
            "innodb_compression_level",
            "GLOBAL",
            "6",
            None,
            None,
            None,
            "YES",
        ),
        (
            "tidb_txn_mode",
            "SESSION,GLOBAL",
            "pessimistic",
            None,
            None,
            Some("pessimistic,optimistic"),
            "NO",
        ),
        (
            "max_connections",
            "INSTANCE",
            "0",
            Some("0"),
            Some("100000"),
            None,
            "NO",
        ),
        (
            "tidb_checksum_table_concurrency",
            "SESSION",
            "4",
            Some("1"),
            Some("256"),
            None,
            "NO",
        ),
        (
            "tidb_prepared_plan_cache_memory_guard_ratio",
            "GLOBAL",
            "0.1",
            Some("0"),
            Some("1"),
            None,
            "NO",
        ),
        (
            "tidb_metric_query_step",
            "SESSION",
            "60",
            Some("10"),
            Some("216000"),
            None,
            "NO",
        ),
        (
            "tidb_enable_async_commit",
            "SESSION,GLOBAL",
            "OFF",
            None,
            None,
            None,
            "NO",
        ),
        (
            "tidb_enable_1pc",
            "SESSION,GLOBAL",
            "OFF",
            None,
            None,
            None,
            "NO",
        ),
        (
            "tidb_mem_oom_action",
            "GLOBAL",
            "CANCEL",
            None,
            None,
            Some("CANCEL,LOG"),
            "NO",
        ),
        (
            "tidb_enable_auto_analyze",
            "SESSION,GLOBAL",
            "ON",
            None,
            None,
            None,
            "NO",
        ),
        (
            "tidb_row_format_version",
            "SESSION,GLOBAL",
            "1",
            Some("1"),
            Some("2"),
            None,
            "NO",
        ),
        (
            "tidb_txn_assertion_level",
            "SESSION,GLOBAL",
            "OFF",
            None,
            None,
            Some("OFF,FAST,STRICT"),
            "NO",
        ),
        (
            "tidb_enable_mutation_checker",
            "SESSION,GLOBAL",
            "OFF",
            None,
            None,
            None,
            "NO",
        ),
        (
            "tidb_pessimistic_txn_fair_locking",
            "SESSION,GLOBAL",
            "OFF",
            None,
            None,
            None,
            "NO",
        ),
        (
            "authentication_ldap_sasl_bind_root_pwd",
            "GLOBAL",
            "",
            None,
            None,
            None,
            "NO",
        ),
        (
            "authentication_ldap_simple_bind_root_pwd",
            "GLOBAL",
            "",
            None,
            None,
            None,
            "NO",
        ),
    ];
    let schema = vec![
        "VARIABLE_NAME".to_string(),
        "VARIABLE_SCOPE".to_string(),
        "DEFAULT_VALUE".to_string(),
        "CURRENT_VALUE".to_string(),
        "MIN_VALUE".to_string(),
        "MAX_VALUE".to_string(),
        "POSSIBLE_VALUES".to_string(),
        "IS_NOOP".to_string(),
    ];
    let rows = VARIABLES
        .iter()
        .map(|(name, scope, default, min, max, possible, noop)| {
            let mut value = current(name).unwrap_or_else(|| (*default).to_string());
            if matches!(
                *name,
                "authentication_ldap_sasl_bind_root_pwd"
                    | "authentication_ldap_simple_bind_root_pwd"
            ) && !value.is_empty()
            {
                value = "******".to_string();
            }
            vec![
                bytes(name),
                bytes(scope),
                bytes(default),
                bytes(&value),
                min.map(bytes).unwrap_or(Datum::Null),
                max.map(bytes).unwrap_or(Datum::Null),
                possible.map(bytes).unwrap_or(Datum::Null),
                bytes(noop),
            ]
        })
        .collect();
    (schema, rows)
}

fn character_sets() -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec![
        "CHARACTER_SET_NAME".to_string(),
        "DEFAULT_COLLATE_NAME".to_string(),
        "DESCRIPTION".to_string(),
        "MAXLEN".to_string(),
    ];
    let rows = CHARSETS
        .iter()
        .map(|cs| {
            vec![
                bytes(cs.name),
                bytes(cs.default_collation),
                bytes(cs.description),
                Datum::I64(cs.maxlen),
            ]
        })
        .collect();
    (schema, rows)
}

fn collations() -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec![
        "COLLATION_NAME".to_string(),
        "CHARACTER_SET_NAME".to_string(),
        "ID".to_string(),
        "IS_DEFAULT".to_string(),
        "IS_COMPILED".to_string(),
        "SORTLEN".to_string(),
        "PAD_ATTRIBUTE".to_string(),
    ];
    let rows = COLLATIONS
        .iter()
        .map(|col| {
            vec![
                bytes(col.name),
                bytes(col.charset),
                Datum::I64(col.id),
                bytes(if col.is_default { "Yes" } else { "" }),
                bytes("Yes"),
                Datum::I64(col.sortlen),
                bytes(if col.no_pad { "NO PAD" } else { "PAD SPACE" }),
            ]
        })
        .collect();
    (schema, rows)
}

fn collation_applicability() -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec![
        "COLLATION_NAME".to_string(),
        "CHARACTER_SET_NAME".to_string(),
    ];
    let rows = COLLATIONS
        .iter()
        .map(|col| vec![bytes(col.name), bytes(col.charset)])
        .collect();
    (schema, rows)
}

fn engines() -> (Vec<String>, Vec<Vec<Datum>>) {
    (
        vec![
            "ENGINE".to_string(),
            "SUPPORT".to_string(),
            "COMMENT".to_string(),
            "TRANSACTIONS".to_string(),
            "XA".to_string(),
            "SAVEPOINTS".to_string(),
        ],
        vec![vec![
            bytes("InnoDB"),
            bytes("DEFAULT"),
            bytes("Supports transactions, row-level locking, and foreign keys"),
            bytes("YES"),
            bytes("YES"),
            bytes("YES"),
        ]],
    )
}

fn sequences(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec![
        "TABLE_CATALOG".to_string(),
        "SEQUENCE_SCHEMA".to_string(),
        "SEQUENCE_NAME".to_string(),
        "CACHE".to_string(),
        "CACHE_VALUE".to_string(),
        "CYCLE".to_string(),
        "INCREMENT".to_string(),
        "MAX_VALUE".to_string(),
        "MIN_VALUE".to_string(),
        "START".to_string(),
        "COMMENT".to_string(),
    ];
    let mut rows = Vec::new();
    for_each_table(is, |db, table| {
        let Some(seq) = &table.sequence else {
            return;
        };
        rows.push(vec![
            bytes("def"),
            bytes(db),
            bytes(table.name.o()),
            Datum::I64(if seq.cache { 1 } else { 0 }),
            Datum::I64(seq.cache_value),
            Datum::I64(if seq.cycle { 1 } else { 0 }),
            Datum::I64(seq.increment),
            Datum::I64(seq.max_value),
            Datum::I64(seq.min_value),
            Datum::I64(seq.start),
            bytes(&seq.comment),
        ]);
    });
    (schema, rows)
}

fn views(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec![
        "TABLE_CATALOG".to_string(),
        "TABLE_SCHEMA".to_string(),
        "TABLE_NAME".to_string(),
        "VIEW_DEFINITION".to_string(),
        "CHECK_OPTION".to_string(),
        "IS_UPDATABLE".to_string(),
        "DEFINER".to_string(),
        "SECURITY_TYPE".to_string(),
        "CHARACTER_SET_CLIENT".to_string(),
        "COLLATION_CONNECTION".to_string(),
    ];
    let mut rows = Vec::new();
    for_each_table(is, |db, table| {
        let Some(view) = &table.view else {
            return;
        };
        // TiDB stores the default `WITH CASCADED CHECK OPTION` for views created
        // without an explicit clause and prints it verbatim in I_S.VIEWS.
        let check_option =
            if view.check_option.is_empty() || view.check_option.eq_ignore_ascii_case("NONE") {
                "CASCADED"
            } else {
                view.check_option.as_str()
            };
        // `root@%` (TiDB `UserIdentity.String()`), not the SHOW CREATE rendering.
        let definer = view.definer.replace('`', "");
        rows.push(vec![
            bytes("def"),
            bytes(db),
            bytes(table.name.o()),
            bytes(&view.select_stmt),
            bytes(check_option),
            bytes("NO"),
            bytes(&definer),
            bytes(&view.security),
            bytes("utf8mb4"),
            bytes("utf8mb4_general_ci"),
        ]);
    });
    (schema, rows)
}

fn empty(cols: &[&str]) -> (Vec<String>, Vec<Vec<Datum>>) {
    (cols.iter().map(|c| (*c).to_string()).collect(), Vec::new())
}

/// `information_schema.PROFILING`: TiDB `setDataForPseudoProfiling` emits one
/// all-zero row whenever the session `profiling` variable is ON.
fn profiling() -> (Vec<String>, Vec<Vec<Datum>>) {
    let columns = vec![
        "QUERY_ID",
        "SEQ",
        "STATE",
        "DURATION",
        "CPU_USER",
        "CPU_SYSTEM",
        "CONTEXT_VOLUNTARY",
        "CONTEXT_INVOLUNTARY",
        "BLOCK_OPS_IN",
        "BLOCK_OPS_OUT",
        "MESSAGES_SENT",
        "MESSAGES_RECEIVED",
        "PAGE_FAULTS_MAJOR",
        "PAGE_FAULTS_MINOR",
        "SWAPS",
        "SOURCE_FUNCTION",
        "SOURCE_FILE",
        "SOURCE_LINE",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    let mut rows = Vec::new();
    if crate::infoschema::thread_profiling() {
        let mut row = Vec::with_capacity(18);
        row.push(Datum::I64(0));
        row.push(Datum::I64(0));
        row.push(bytes(""));
        for _ in 0..3 {
            row.push(Datum::Decimal(sealdb_types::MyDecimal::from_i64(0)));
        }
        for _ in 0..9 {
            row.push(Datum::I64(0));
        }
        row.push(bytes(""));
        row.push(bytes(""));
        row.push(Datum::I64(0));
        rows.push(row);
    }
    (columns, rows)
}

/// `information_schema.ATTRIBUTES`: TiDB placement attributes of tables and
/// partitions (`ALTER TABLE … ATTRIBUTES`, `ALTER TABLE … PARTITION p
/// ATTRIBUTES`). IDs mirror TiDB's `attrs.GetAttrID`.
fn attributes(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let schema = vec!["ID".to_string(), "ATTRIBUTES".to_string()];
    let mut rows = Vec::new();
    for db in is.all_schemas() {
        for table in is.schema_tables(db.name.o()) {
            let prefix = format!("schema/{}/{}", db.name.o(), table.name.o());
            if !table.attributes.is_empty() {
                rows.push(vec![
                    bytes(&prefix),
                    bytes(&attributes_json(&table.attributes)),
                ]);
            }
            if let Some(partition) = &table.partition {
                for def in &partition.definitions {
                    if def.attributes.is_empty() {
                        continue;
                    }
                    rows.push(vec![
                        bytes(&format!("{prefix}/partition/{}", def.name.o())),
                        bytes(&attributes_json(&def.attributes)),
                    ]);
                }
            }
        }
    }
    (schema, rows)
}

/// `information_schema.INSPECTION_RULES`: the built-in rule names usable with
/// `INSPECTION_RESULT` / `INSPECTION_SUMMARY`, tagged `inspection` (single
/// diagnostic checks) or `summary` (metric families).
fn inspection_rules() -> (Vec<String>, Vec<Vec<Datum>>) {
    const RULES: &[(&str, &str)] = &[
        ("config", "inspection"),
        ("version", "inspection"),
        ("node-load", "inspection"),
        ("critical-error", "inspection"),
        ("threshold-check", "inspection"),
        ("all", "summary"),
        ("all-load", "summary"),
        ("cpu", "summary"),
        ("memory", "summary"),
        ("io", "summary"),
        ("network", "summary"),
        ("region", "summary"),
        ("time", "summary"),
        ("tikv", "summary"),
        ("pd", "summary"),
    ];
    let schema = vec!["RULE".to_string(), "TYPE".to_string()];
    let rows = RULES
        .iter()
        .map(|(rule, tp)| vec![bytes(rule), bytes(tp)])
        .collect();
    (schema, rows)
}

/// Render an attribute map as the JSON object TiDB stores in `ATTRIBUTES`.
fn attributes_json(attributes: &[(String, String)]) -> String {
    let body = attributes
        .iter()
        .map(|(key, value)| {
            format!(
                "\"{}\":\"{}\"",
                key.replace('"', "\\\""),
                value.replace('"', "\\\"")
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!("{{{body}}}")
}

fn for_each_table(is: &InfoSchema, mut f: impl FnMut(&str, &TableInfo)) {
    // Global temporary tables are part of the catalog (TiDB `GlobalTemporary`),
    // so every `information_schema` listing includes them.
    for (db, table) in is.listing_tables() {
        f(db, table);
    }
}

fn constraint_name(idx: &IndexInfo) -> &str {
    if idx.primary { "PRIMARY" } else { idx.name.o() }
}

fn column_key(table: &TableInfo, column: &str) -> &'static str {
    let mut mul = false;
    for idx in &table.indices {
        if idx
            .columns
            .iter()
            .any(|col| col.name.o().eq_ignore_ascii_case(column))
        {
            if idx.primary {
                return "PRI";
            }
            if idx.unique && idx.columns.len() == 1 {
                return "UNI";
            }
            mul = true;
        }
    }
    if mul { "MUL" } else { "" }
}

struct Charset {
    name: &'static str,
    default_collation: &'static str,
    description: &'static str,
    maxlen: i64,
}

struct Collation {
    name: &'static str,
    charset: &'static str,
    id: i64,
    is_default: bool,
    /// TiDB `charset.Collation.SortLen`: weight bytes per character (`0` for
    /// the 0900 UCA collations, which sort by weight tables).
    sortlen: i64,
    /// `binary` / `*_0900_*` are NO PAD; everything else pads with spaces.
    no_pad: bool,
}

const CHARSETS: &[Charset] = &[
    Charset {
        name: "ascii",
        default_collation: "ascii_bin",
        description: "US ASCII",
        maxlen: 1,
    },
    Charset {
        name: "binary",
        default_collation: "binary",
        description: "binary",
        maxlen: 1,
    },
    Charset {
        name: "gbk",
        default_collation: "gbk_chinese_ci",
        description: "Chinese Internal Code Specification",
        maxlen: 2,
    },
    Charset {
        name: "latin1",
        default_collation: "latin1_bin",
        description: "Latin1",
        maxlen: 1,
    },
    Charset {
        name: "utf8",
        default_collation: "utf8_bin",
        description: "UTF-8 Unicode",
        maxlen: 3,
    },
    Charset {
        name: "utf8mb4",
        default_collation: "utf8mb4_bin",
        description: "UTF-8 Unicode",
        maxlen: 4,
    },
];

/// TiDB's `charset.Collations`, in the order `information_schema.COLLATIONS`
/// and `SHOW COLLATION` list them (alphabetical by name).
const COLLATIONS: &[Collation] = &[
    Collation {
        name: "ascii_bin",
        charset: "ascii",
        id: 65,
        is_default: true,
        sortlen: 1,
        no_pad: false,
    },
    Collation {
        name: "binary",
        charset: "binary",
        id: 63,
        is_default: true,
        sortlen: 1,
        no_pad: true,
    },
    Collation {
        name: "gbk_bin",
        charset: "gbk",
        id: 87,
        is_default: false,
        sortlen: 1,
        no_pad: false,
    },
    Collation {
        name: "gbk_chinese_ci",
        charset: "gbk",
        id: 28,
        is_default: true,
        sortlen: 1,
        no_pad: false,
    },
    Collation {
        name: "latin1_bin",
        charset: "latin1",
        id: 47,
        is_default: true,
        sortlen: 1,
        no_pad: false,
    },
    Collation {
        name: "utf8_bin",
        charset: "utf8",
        id: 83,
        is_default: true,
        sortlen: 1,
        no_pad: false,
    },
    Collation {
        name: "utf8_general_ci",
        charset: "utf8",
        id: 33,
        is_default: false,
        sortlen: 1,
        no_pad: false,
    },
    Collation {
        name: "utf8_unicode_ci",
        charset: "utf8",
        id: 192,
        is_default: false,
        sortlen: 8,
        no_pad: false,
    },
    Collation {
        name: "utf8mb4_0900_ai_ci",
        charset: "utf8mb4",
        id: 255,
        is_default: false,
        sortlen: 0,
        no_pad: true,
    },
    Collation {
        name: "utf8mb4_0900_bin",
        charset: "utf8mb4",
        id: 309,
        is_default: false,
        sortlen: 1,
        no_pad: true,
    },
    Collation {
        name: "utf8mb4_bin",
        charset: "utf8mb4",
        id: 46,
        is_default: true,
        sortlen: 1,
        no_pad: false,
    },
    Collation {
        name: "utf8mb4_general_ci",
        charset: "utf8mb4",
        id: 45,
        is_default: false,
        sortlen: 1,
        no_pad: false,
    },
    Collation {
        name: "utf8mb4_unicode_ci",
        charset: "utf8mb4",
        id: 224,
        is_default: false,
        sortlen: 8,
        no_pad: false,
    },
];

/// One `mysql.stats_*` row source: the physical table id plus the table's
/// statistics (live, or the soft-deleted snapshot from `DROP STATS`).
fn stats_rows(is: &InfoSchema) -> Vec<(i64, sealdb_statistics::table::Table)> {
    let Some(stats) = is.stats() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for db in is.all_schemas() {
        let db_name = db.name.l().to_string();
        if db_name.eq_ignore_ascii_case("information_schema")
            || db_name.eq_ignore_ascii_case("mysql")
        {
            continue;
        }
        for table in is.schema_tables(&db_name) {
            let name = table.name.l().to_string();
            if let Some(raw) = stats.raw_table(&db_name, &name) {
                out.push((table.id, raw));
            }
        }
    }
    out.sort_by_key(|(id, _)| *id);
    out
}

fn stats_meta(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let columns = vec![
        "table_id".to_string(),
        "version".to_string(),
        "modify_count".to_string(),
        "count".to_string(),
        "last_stats_histograms_version".to_string(),
    ];
    let rows = stats_rows(is)
        .into_iter()
        .map(|(id, stats)| {
            vec![
                Datum::I64(id),
                Datum::I64(stats.version as i64),
                Datum::I64(stats.modify_count as i64),
                Datum::I64(stats.count as i64),
                Datum::I64(stats.version as i64),
            ]
        })
        .collect();
    (columns, rows)
}

fn stats_histograms(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let columns = vec![
        "table_id".to_string(),
        "is_index".to_string(),
        "hist_id".to_string(),
        "distinct_count".to_string(),
        "null_count".to_string(),
        "modify_count".to_string(),
        "version".to_string(),
        "cm_sketch".to_string(),
        "stats_ver".to_string(),
        "last_analyze_pos".to_string(),
        "tot_col_size".to_string(),
        "correlation".to_string(),
        "last_update_version".to_string(),
        "flag".to_string(),
    ];
    let mut rows = Vec::new();
    for (id, stats) in stats_rows(is) {
        for (pos, (_, column)) in stats.columns.iter().enumerate() {
            rows.push(vec![
                Datum::I64(id),
                Datum::I64(0),
                Datum::I64(pos as i64 + 1),
                Datum::I64(column.ndv as i64),
                Datum::I64(column.null_count as i64),
                Datum::I64(0),
                Datum::I64(stats.version as i64),
                Datum::Null,
                Datum::I64(2),
                bytes(""),
                Datum::I64(column.tot_col_size as i64),
                Datum::I64(0),
                Datum::I64(stats.version as i64),
                Datum::I64(0),
            ]);
        }
        // A plain index analyzed by SealDB has no index histogram of its own
        // (`IndexStats::placeholder`): TiDB's `mysql.stats_histograms` row
        // mirrors the key column, which SealDB already reports as that column.
        // Placeholders are skipped without consuming a `hist_id` slot.
        for (pos, (_, index)) in stats
            .indices
            .iter()
            .filter(|(_, index)| !index.placeholder)
            .enumerate()
        {
            rows.push(vec![
                Datum::I64(id),
                Datum::I64(1),
                Datum::I64(pos as i64 + 1),
                Datum::I64(index.ndv as i64),
                Datum::I64(index.null_count as i64),
                Datum::I64(0),
                Datum::I64(stats.version as i64),
                Datum::Null,
                Datum::I64(index.stats_ver as i64),
                bytes(""),
                Datum::I64(0),
                Datum::I64(0),
                Datum::I64(stats.version as i64),
                Datum::I64(0),
            ]);
        }
    }
    (columns, rows)
}

fn stats_buckets(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let columns = vec![
        "table_id".to_string(),
        "is_index".to_string(),
        "hist_id".to_string(),
        "bucket_id".to_string(),
        "count".to_string(),
        "repeats".to_string(),
        "upper_bound".to_string(),
        "lower_bound".to_string(),
        "ndv".to_string(),
    ];
    let mut rows = Vec::new();
    for (id, stats) in stats_rows(is) {
        for (pos, (_, column)) in stats.columns.iter().enumerate() {
            let Some(histogram) = column.histogram.as_ref() else {
                continue;
            };
            for (bucket_id, bucket) in histogram.buckets.iter().enumerate() {
                rows.push(vec![
                    Datum::I64(id),
                    Datum::I64(0),
                    Datum::I64(pos as i64 + 1),
                    Datum::I64(bucket_id as i64),
                    Datum::I64(bucket.count as i64),
                    Datum::I64(bucket.repeats as i64),
                    bytes(&bucket.upper),
                    bytes(&bucket.lower),
                    Datum::I64(bucket.ndv as i64),
                ]);
            }
        }
        for (pos, (_, index)) in stats
            .indices
            .iter()
            .filter(|(_, index)| !index.placeholder)
            .enumerate()
        {
            let Some(histogram) = index.histogram.as_ref() else {
                continue;
            };
            for (bucket_id, bucket) in histogram.buckets.iter().enumerate() {
                rows.push(vec![
                    Datum::I64(id),
                    Datum::I64(1),
                    Datum::I64(pos as i64 + 1),
                    Datum::I64(bucket_id as i64),
                    Datum::I64(bucket.count as i64),
                    Datum::I64(bucket.repeats as i64),
                    bytes(&String::from_utf8_lossy(&bucket.upper)),
                    bytes(&String::from_utf8_lossy(&bucket.lower)),
                    Datum::I64(bucket.ndv as i64),
                ]);
            }
        }
    }
    (columns, rows)
}

fn stats_top_n(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let columns = vec![
        "table_id".to_string(),
        "is_index".to_string(),
        "hist_id".to_string(),
        "value".to_string(),
        "count".to_string(),
    ];
    let mut rows = Vec::new();
    for (id, stats) in stats_rows(is) {
        for (pos, (_, column)) in stats.columns.iter().enumerate() {
            let Some(topn) = column.topn.as_ref() else {
                continue;
            };
            for (value, count) in &topn.items {
                rows.push(vec![
                    Datum::I64(id),
                    Datum::I64(0),
                    Datum::I64(pos as i64 + 1),
                    bytes(value),
                    Datum::I64(*count as i64),
                ]);
            }
        }
        for (pos, (_, index)) in stats
            .indices
            .iter()
            .filter(|(_, index)| !index.placeholder)
            .enumerate()
        {
            for (value, count) in &index.topn {
                rows.push(vec![
                    Datum::I64(id),
                    Datum::I64(1),
                    Datum::I64(pos as i64 + 1),
                    bytes(&String::from_utf8_lossy(value)),
                    Datum::I64(*count as i64),
                ]);
            }
        }
    }
    (columns, rows)
}

/// `mysql.stats_table_locked`: `LOCK STATS` rows (TiDB stores one row per
/// locked table / partition id with the stats version it froze).
fn stats_table_locked(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let columns = vec![
        "table_id".to_string(),
        "modify_count".to_string(),
        "count".to_string(),
        "version".to_string(),
    ];
    let rows = is
        .stats()
        .map(|stats| {
            stats
                .locked_ids()
                .into_iter()
                .map(|id| vec![Datum::I64(id), Datum::I64(0), Datum::I64(0), Datum::I64(0)])
                .collect()
        })
        .unwrap_or_default();
    (columns, rows)
}

/// `mysql.stats_extended`: extended statistics registered by
/// `ALTER TABLE … ADD STATS_EXTENDED` / refreshed by `ANALYZE`.
fn stats_extended(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let columns = vec![
        "name".to_string(),
        "type".to_string(),
        "column_ids".to_string(),
        "stats".to_string(),
        "status".to_string(),
        "version".to_string(),
    ];
    let rows = is
        .stats()
        .map(|stats| {
            stats
                .all_extended_stats()
                .into_iter()
                .map(|(_, item)| {
                    let value = match item.stats {
                        Some(v) => match sealdb_types::MyDecimal::parse(&format!("{v:.6}")) {
                            Ok(decimal) => Datum::Decimal(decimal),
                            Err(_) => Datum::Null,
                        },
                        None => Datum::Null,
                    };
                    vec![
                        Datum::Bytes(item.name.into_bytes()),
                        Datum::Bytes(item.kind.into_bytes()),
                        Datum::Bytes(item.columns.join(",").into_bytes()),
                        value,
                        Datum::I64(item.status),
                        Datum::U64(0),
                    ]
                })
                .collect()
        })
        .unwrap_or_default();
    (columns, rows)
}

/// `mysql.stats_fm_sketch`: one row per FM sketch TiDB keeps for a histogram.
/// Only partitioned tables persist them in the golden output, so plain tables
/// contribute nothing.
fn stats_fm_sketch(is: &InfoSchema) -> (Vec<String>, Vec<Vec<Datum>>) {
    let columns = vec![
        "table_id".to_string(),
        "partition_id".to_string(),
        "hist_id".to_string(),
        "sketch".to_string(),
    ];
    let rows = is
        .stats()
        .map(|stats| {
            stats
                .fm_sketch_ids()
                .into_iter()
                .map(|(table_id, partition_id, hist_id)| {
                    vec![
                        Datum::I64(table_id),
                        Datum::I64(partition_id),
                        Datum::I64(hist_id),
                        Datum::Bytes(Vec::new()),
                    ]
                })
                .collect()
        })
        .unwrap_or_default();
    (columns, rows)
}

fn format_list_partition_description(
    entries: &[sealdb_meta::ListInEntry],
    list_columns: bool,
) -> String {
    entries
        .iter()
        .map(|e| match e {
            sealdb_meta::ListInEntry::Default => "DEFAULT".to_string(),
            sealdb_meta::ListInEntry::Row(row) => {
                let multi = list_columns && row.len() > 1;
                let inner = row
                    .iter()
                    .map(|lit| match lit {
                        sealdb_meta::ListLiteral::Null => "NULL".to_string(),
                        sealdb_meta::ListLiteral::Number(n) => n.clone(),
                        sealdb_meta::ListLiteral::String(s) => {
                            sealdb_meta::render_list_string_literal(s)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                if multi { format!("({inner})") } else { inner }
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn bytes(value: &str) -> Datum {
    Datum::Bytes(value.as_bytes().to_vec())
}
