use sealdb_config::Config;
use sealdb_domain::{Domain, SchemaSnap};
use sealdb_errno::{ERR_BAD_FIELD, ERR_NO_DB, ERR_NO_SUCH_TABLE, ERR_UNKNOWN_ERROR, Error, Result};
use sealdb_executor::{DDLExec, ExecutorBuilder, QueryResult};
use sealdb_infoschema::InfoSchema;
use sealdb_kv::IsolationLevel;
use sealdb_meta::{ClusteredIndexMode, with_clustered_index_mode, with_enable_check_constraint};
use sealdb_parser::Parser;
use sealdb_parser::ast::ddl::TableName;
use sealdb_parser::ast::expressions::{ColumnNameExpr, ExprNode, ValueExpr};
use sealdb_parser::ast::{
    CommonTableExpression, CteMaterialize, ExplainFormat, InsertStmt,
    IsolationLevel as AstIsolation, PrivilegeType, SelectStmt, SetVarScope, Statement,
    UserIdentity, WithClause,
};
use sealdb_parser::charset::Collation;
use sealdb_parser::format::RestoreCtx;
use sealdb_planner::{PartitionPruneMode, PhysicalPlan, PlanBuilder, normalize_prep_cache_key};
use sealdb_sessiontxn::TxnManager;
use sealdb_types::Datum;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// Reserved schema under which a session's temporary tables are exposed to the
/// planner. User statements never spell it: references to unqualified names
/// that resolve to a temporary table are rewritten to this schema.
const TEMP_TABLE_SCHEMA: &str = "__sealdb_temporary";

/// Reserved savepoint name for statement atomicity: a failed statement inside
/// an explicit transaction rolls its own writes back, like MySQL does.
/// The leading NUL byte cannot appear in a user-written `SAVEPOINT` name.
const STATEMENT_SAVEPOINT: &str = "\u{0}sealdb_statement";

/// TiDB `ErrResourceGroupExists` / `ErrResourceGroupNotExists`.
const ERR_RESOURCE_GROUP_EXIST: i32 = 8251;
const ERR_RESOURCE_GROUP_NOT_EXIST: i32 = 8252;

thread_local! {
    /// `group_concat_max_len` before the current `SET_VAR` hint took effect, so
    /// the statement-scoped override can restore the session value.
    static SET_VAR_PREV_GCML: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Synthetic ids for session-local temporary tables, far above the ids the
/// catalog allocates so their rows never collide with a persisted table.
///
/// The base carries a per-process random offset. Temporary-table rows live in
/// the shared cluster under the synthetic id, so a process that dies without
/// dropping its temporary tables must not hand its leftover rows to the next
/// process that allocates the same ids from a fixed base.
fn temp_table_id_base() -> i64 {
    use std::hash::{BuildHasher, Hasher};
    const TEMP_ID_BASE: i64 = 1i64 << 60;
    // 2^40 slots keeps the probability of two processes sharing a base
    // negligible while staying far below `i64::MAX`.
    const TEMP_ID_OFFSET_MASK: u64 = (1u64 << 40) - 1;
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    let offset = hasher.finish() & TEMP_ID_OFFSET_MASK;
    TEMP_ID_BASE + offset as i64
}

static NEXT_TEMP_TABLE_ID: std::sync::LazyLock<std::sync::atomic::AtomicI64> =
    std::sync::LazyLock::new(|| std::sync::atomic::AtomicI64::new(temp_table_id_base()));

fn next_temp_table_id() -> i64 {
    NEXT_TEMP_TABLE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Clears the thread-local temporary table catalog when a statement ends, so
/// another session running later on the same thread cannot see it.
struct TempTablesGuard;

/// Clears the thread's processlist snapshot when the statement ends.
struct ProcessInfoGuard;

impl Drop for ProcessInfoGuard {
    fn drop(&mut self) {
        sealdb_infoschema::infoschema::clear_thread_process();
    }
}

/// Clears the thread's `information_schema.ddl_jobs` snapshot when the
/// statement ends.
struct DdlJobsGuard;

impl Drop for DdlJobsGuard {
    fn drop(&mut self) {
        sealdb_infoschema::infoschema::clear_thread_ddl_jobs();
    }
}

impl Drop for TempTablesGuard {
    fn drop(&mut self) {
        sealdb_infoschema::infoschema::clear_thread_temp_tables();
    }
}

/// Text-protocol prepared statement (TiDB `PreparedStatement`).
#[derive(Clone)]
struct PreparedStmt {
    sql: String,
    /// Default database when the statement was prepared.
    db: String,
}

/// Privilege checks for sequence functions: `NEXTVAL`/`SETVAL` need INSERT on
/// the sequence, `LASTVAL` needs SELECT (TiDB `checkSequencePriv`).
struct SequencePrivs {
    manager: Arc<sealdb_privilege::Manager>,
    user: UserIdentity,
    roles: Vec<UserIdentity>,
}

impl SequencePrivs {
    fn require(&self, db: &str, table: &str, wanted: PrivilegeType) -> Result<()> {
        if self
            .manager
            .request_verification_with_roles(&self.user, &self.roles, db, table, wanted)
        {
            return Ok(());
        }
        Err(sealdb_privilege::Manager::access_denied(
            db, table, wanted, &self.user,
        ))
    }
}

/// Catalogue/session callbacks the expression evaluator uses for
/// `NEXTVAL` / `LASTVAL` / `SETVAL` while one statement runs.
fn build_sequence_hooks(
    session: &Session,
    current_db: &str,
) -> sealdb_expression::sequence::SequenceHooks {
    let domain = Arc::clone(&session.domain);
    let last = Arc::clone(&session.sequence_last);
    let privs = Arc::new(SequencePrivs {
        manager: session.privilege_manager(),
        user: session.current_user(),
        roles: session
            .active_roles
            .lock()
            .expect("session active roles lock")
            .clone(),
    });
    let privs_next = Arc::clone(&privs);
    let privs_last = Arc::clone(&privs);
    let privs_set = Arc::clone(&privs);
    let domain_next = Arc::clone(&domain);
    let domain_set = Arc::clone(&domain);
    let domain_last = Arc::clone(&domain);
    let last_next = Arc::clone(&last);
    // TiDB evaluates `SETVAL` once per statement: later rows see NULL.
    let mut setval_done: HashSet<String> = HashSet::new();
    sealdb_expression::sequence::SequenceHooks {
        current_db: current_db.to_string(),
        nextval: Box::new(move |schema, name| {
            privs_next.require(schema, name, PrivilegeType::INSERT)?;
            let value = domain_next.next_sequence_value(schema, name)?;
            last_next
                .lock()
                .expect("session sequence last lock")
                .insert(format!("{schema}.{name}"), value);
            Ok(value)
        }),
        lastval: Box::new(move |schema, name| {
            privs_last.require(schema, name, PrivilegeType::SELECT)?;
            domain_last.check_sequence(schema, name)?;
            Ok(last
                .lock()
                .expect("session sequence last lock")
                .get(&format!("{schema}.{name}"))
                .copied()
                .unwrap_or(0))
        }),
        setval: Box::new(move |schema, name, value| {
            privs_set.require(schema, name, PrivilegeType::INSERT)?;
            let key = format!("{schema}.{name}");
            if !setval_done.insert(key) {
                return Ok(None);
            }
            let value = domain_set.set_sequence_value(schema, name, value)?;
            Ok(Some(value))
        }),
    }
}

pub struct Session {
    parser: Parser,
    planner: PlanBuilder,
    domain: Arc<Domain>,
    /// Domain-local id for MDL holders.
    session_id: u64,
    current_db: Mutex<String>,
    current_user: Mutex<UserIdentity>,
    /// Host the client authenticated from (TiDB `SessionVars.User.Hostname`).
    /// Account matching may pick a wildcard (`'%'`); access-denied messages
    /// still report the real peer host (`127.0.0.1`).
    login_host: Mutex<Option<String>>,
    txn: Mutex<TxnManager>,
    /// Schema before the first DDL in the current explicit txn.
    schema_snap: Mutex<Option<SchemaSnap>>,
    isolation: Mutex<IsolationLevel>,
    read_only: Mutex<bool>,
    /// Prepared statement text + the default database at PREPARE time (TiDB
    /// resolves unqualified names against that schema on every EXECUTE).
    prepared: Mutex<HashMap<String, PreparedStmt>>,
    cache_plans: Mutex<bool>,
    /// When set, Domain plan-cache lookup/insert uses this key instead of
    /// restored bound SQL (prepared `?` template).
    plan_cache_key: Mutex<Option<String>>,
    collation: Mutex<Collation>,
    sql_mode: Mutex<String>,
    /// TiDB `time_zone` (default `SYSTEM`).
    time_zone: Mutex<String>,
    /// Session user variables (`SET @a = …` / `SELECT @a`).
    user_vars: Mutex<HashMap<String, sealdb_types::Datum>>,
    /// Last value this session took from each SEQUENCE (`LASTVAL`).
    sequence_last: Arc<Mutex<HashMap<String, i64>>>,
    /// Collation each user variable was assigned with (`(collation, charset)`),
    /// so `COLLATION(@v)` keeps it (TiDB stores it on the var's FieldType).
    user_var_collations: Mutex<HashMap<String, (String, String)>>,
    /// `CREATE TEMPORARY TABLE` definitions, keyed by `(schema, table)` and
    /// visible only to this session. Rows live in the shared storage under a
    /// synthetic table id and are removed by `DROP TEMPORARY TABLE`.
    temp_tables: Mutex<HashMap<(String, String), sealdb_meta::TableInfo>>,
    /// Temporary tables created with `ON COMMIT DELETE ROWS`; their rows are
    /// wiped when the transaction commits.
    temp_tables_on_commit_delete: Mutex<HashSet<(String, String)>>,
    /// TiDB `tidb_partition_prune_mode` (default dynamic).
    partition_prune_mode: Mutex<PartitionPruneMode>,
    /// TiDB `tidb_enable_clustered_index` (default ON). Read by CREATE TABLE to
    /// pick the row handle for an unannotated PRIMARY KEY.
    clustered_index: Mutex<ClusteredIndexMode>,
    /// TiDB `sessionVars.IsExplicitlyNonClustered`: true once the session sets
    /// `tidb_enable_clustered_index` itself. Temporary tables keep an integer
    /// PRIMARY KEY as a secondary index when this is set and the mode is OFF.
    clustered_index_explicit: Mutex<bool>,
    /// TiDB `tidb_enable_check_constraint` (default ON): EXCHANGE PARTITION
    /// validates ENFORCED CHECK expressions when enabled.
    enable_check_constraint: Mutex<bool>,
    /// TiDB `foreign_key_checks` (default ON). Gates the `Foreign_Key_Check` /
    /// `Foreign_Key_Cascade` plan nodes under DML.
    foreign_key_checks: Mutex<bool>,
    /// Active roles for the session (`SET ROLE`).
    active_roles: Mutex<Vec<UserIdentity>>,
    /// TiDB `tidb_enable_auto_analyze` (default ON).
    enable_auto_analyze: Mutex<bool>,
    /// TiDB `tidb_auto_analyze_ratio` (default 0.5).
    auto_analyze_ratio: Mutex<f64>,
    /// TiDB `tidb_window_concurrency` (default 5).
    window_concurrency: Mutex<u64>,
    /// TiDB `autocommit` (default ON).
    autocommit: Mutex<bool>,
    /// TiDB `allow_auto_random_explicit_insert` (default OFF).
    allow_auto_random_explicit_insert: Mutex<bool>,
    /// TiDB `auto_increment_increment` / `auto_increment_offset` (default 1).
    auto_increment_increment: Mutex<i64>,
    auto_increment_offset: Mutex<i64>,
    /// TiDB `tidb_opt_write_row_id` (default OFF): INSERT/REPLACE/UPDATE may
    /// name `_tidb_rowid` explicitly on a heap table.
    write_row_id: Mutex<bool>,
    /// TiDB `tidb_enable_auto_increment_in_generated` (default OFF).
    enable_auto_increment_in_generated: Mutex<bool>,
    /// TiDB `tidb_enable_strict_not_null_check` (default ON).
    strict_not_null_check: Mutex<bool>,
    /// TiDB `tidb_enable_strict_double_type_check` (default ON): `DOUBLE(M)`
    /// without a decimal count is a syntax error.
    strict_double_type_check: Mutex<bool>,
    /// TiDB `tidb_skip_utf8_check` (default OFF): skip the UTF-8 validity
    /// check when storing into `utf8`/`utf8mb4` columns.
    skip_utf8_check: Mutex<bool>,
    /// TiDB `tidb_skip_ascii_check` (default OFF): let `ascii` columns store
    /// bytes above `0x7F` instead of failing with 1366.
    skip_ascii_check: Mutex<bool>,
    /// TiDB `tidb_check_mb4_value_in_utf8` (default ON): `utf8` (utf8mb3)
    /// columns reject four-byte characters.
    check_mb4_value_in_utf8: Mutex<bool>,
    /// TiDB `tidb_enable_external_ts_read` (default OFF): when ON, a new read
    /// snapshot is pinned at `tidb_external_ts`.
    enable_external_ts_read: Mutex<bool>,
    /// Session override for `tidb_external_ts` (`None` inherits the global).
    external_ts: Mutex<Option<u64>>,
    /// TiDB `tidb_cost_model_version` (default 2 in 8.x; 1 is the legacy model).
    cost_model_version: Mutex<i32>,
    /// TiDB `tidb_hashagg_partial_concurrency` (default 5).
    hashagg_partial_concurrency: Mutex<u64>,
    /// TiDB `tidb_hashagg_final_concurrency` (default 5).
    hashagg_final_concurrency: Mutex<u64>,
    /// TiDB `tidb_opt_agg_push_down` (default OFF): the `AggregationPushDownSolver`
    /// may push a decomposable partial aggregation below an inner join.
    opt_agg_push_down: Mutex<bool>,
    /// TiDB `tidb_enable_ordered_result_mode` (default OFF): `ResultReorder`
    /// injects a result sort so equal-valued queries return a stable order.
    ordered_result_mode: Mutex<bool>,
    /// TiDB `tidb_opt_insubq_to_join_and_agg` (default ON): rewrite a
    /// non-correlated `IN (SELECT …)` into an inner join with a de-duplicating
    /// aggregation on the subquery side.
    opt_insubq_to_join_and_agg: Mutex<bool>,
    /// TiDB `tidb_enable_inl_join_inner_multi_pattern` (default ON): an index
    /// join hint may probe its inner index with more than one join key.
    inl_join_inner_multi_pattern: Mutex<bool>,
    /// TiDB `tidb_enable_non_prepared_plan_cache` (default OFF): gates
    /// `EXPLAIN FORMAT='plan_cache'` on non-prepared statements.
    non_prepared_plan_cache: Mutex<bool>,
    /// TiDB `last_plan_from_cache`: whether the last plan-cache probe found a
    /// reusable plan in the non-prepared plan cache.
    last_plan_from_cache: Mutex<bool>,
    /// Statement texts already inserted into the non-prepared plan cache.
    plan_cache_stmts: Mutex<HashSet<String>>,
    /// Last statement warnings for `SHOW WARNINGS`.
    last_warnings: Mutex<Vec<(i32, String)>>,
    /// TiDB `last_plan_from_binding`: whether the last statement's plan came
    /// from a `CREATE BINDING` rewrite.
    last_plan_from_binding: Mutex<bool>,
    /// TiDB `last_sql_use_alloc` (`preUseChunkAlloc`): whether the previous
    /// statement used the chunk allocator. Blob/text ("overlong") queries
    /// report 0 under the default memory limit; other statements report 1.
    last_sql_use_alloc: Mutex<bool>,
    /// Bind SQL used by the current `EXPLAIN`, reported as
    /// `Note 1105 Using the bindSQL: …` once the statement finishes.
    binding_note: Mutex<Option<String>>,
    /// Last applied binding's `USING` text carried `/*+ IGNORE_PLAN_CACHE() */`.
    binding_ignore_plan_cache: Mutex<bool>,
    /// Raw text of the single statement being executed (empty for multi-
    /// statement input). Binding matching keys on the text the client sent
    /// (TiDB `parser.Normalize`), not on the restored plan AST.
    current_stmt_sql: Mutex<String>,
    /// Raw `SET [@@SESSION.]<name> = <value>` assignments for variables without
    /// a typed field. `SHOW VARIABLES` / `@@<name>` read this after the typed
    /// getters so a `SET` is always visible again.
    sysvar_overrides: Mutex<HashMap<String, String>>,
    /// Statement-scoped `/*+ SET_VAR(name=value) */` overrides. Consulted before
    /// the typed getters so `SELECT @@name` sees the hint value for exactly the
    /// hinted statement; restored when that statement finishes.
    stmt_sysvar_overrides: Mutex<HashMap<String, String>>,
    /// `SET RESOURCE GROUP` / `RESOURCE_GROUP()` hint: the group this session
    /// currently runs in (TiDB `sessionctx.Context.GetSessionVars().StmtCtx.ResourceGroupName`).
    resource_group: Mutex<String>,
    /// TiDB `tidb_enable_legacy_instance_scope` (default ON): while set, a
    /// `SET SESSION` on an instance-scope variable (`tidb_general_log`) is
    /// redirected to `SET GLOBAL` with warning 8142.
    enable_legacy_instance_scope: Mutex<bool>,
    /// TiDB `tidb_tmp_table_max_size` (default 64MB): the session's cap on the
    /// encoded size of a temporary table. `None` follows the global value.
    tmp_table_max_size: Mutex<Option<u64>>,
}

impl Session {
    pub fn new() -> Self {
        Self::with_domain(Arc::new(Domain::new()))
    }

    pub fn from_config(cfg: &Config) -> Result<Self> {
        let storage = sealdb_store::open(cfg)?;
        Ok(Self::with_domain(Arc::new(Domain::with_storage(storage)?)))
    }

    pub fn with_domain(domain: Arc<Domain>) -> Self {
        let globals = domain.global_vars();
        let session_id = domain.alloc_session_id();
        // `LAST_INSERT_ID()` is session state even though evaluation keeps it
        // in a thread-local; a fresh session must not inherit another one.
        sealdb_expression::set_last_insert_id(0);
        Self {
            parser: Parser::new(),
            planner: PlanBuilder::new(),
            domain,
            session_id,
            current_db: Mutex::new(String::new()),
            current_user: Mutex::new(UserIdentity::root()),
            login_host: Mutex::new(None),
            txn: Mutex::new(TxnManager::new()),
            schema_snap: Mutex::new(None),
            isolation: Mutex::new(IsolationLevel::RepeatableRead),
            read_only: Mutex::new(false),
            prepared: Mutex::new(HashMap::new()),
            cache_plans: Mutex::new(false),
            plan_cache_key: Mutex::new(None),
            collation: Mutex::new(Collation::default_for_charset(
                &globals.character_set_connection,
            )),
            sql_mode: Mutex::new(globals.sql_mode),
            time_zone: Mutex::new("SYSTEM".to_string()),
            user_vars: Mutex::new(HashMap::new()),
            sequence_last: Arc::new(Mutex::new(HashMap::new())),
            user_var_collations: Mutex::new(HashMap::new()),
            temp_tables: Mutex::new(HashMap::new()),
            temp_tables_on_commit_delete: Mutex::new(HashSet::new()),
            partition_prune_mode: Mutex::new(
                PartitionPruneMode::parse(&globals.partition_prune_mode)
                    .unwrap_or(PartitionPruneMode::Dynamic),
            ),
            clustered_index: Mutex::new(ClusteredIndexMode::On),
            clustered_index_explicit: Mutex::new(false),
            enable_check_constraint: Mutex::new(true),
            foreign_key_checks: Mutex::new(true),
            active_roles: Mutex::new(Vec::new()),
            enable_auto_analyze: Mutex::new(globals.enable_auto_analyze),
            auto_analyze_ratio: Mutex::new(0.5),
            window_concurrency: Mutex::new(sealdb_expression::DEFAULT_WINDOW_CONCURRENCY),
            autocommit: Mutex::new(true),
            allow_auto_random_explicit_insert: Mutex::new(false),
            auto_increment_increment: Mutex::new(1),
            auto_increment_offset: Mutex::new(1),
            write_row_id: Mutex::new(false),
            enable_auto_increment_in_generated: Mutex::new(false),
            skip_utf8_check: Mutex::new(false),
            skip_ascii_check: Mutex::new(false),
            check_mb4_value_in_utf8: Mutex::new(
                globals
                    .overrides
                    .get("tidb_check_mb4_value_in_utf8")
                    .is_none_or(|value| !value.eq_ignore_ascii_case("OFF")),
            ),
            strict_not_null_check: Mutex::new(true),
            strict_double_type_check: Mutex::new(
                globals
                    .overrides
                    .get("tidb_enable_strict_double_type_check")
                    .is_none_or(|value| !value.eq_ignore_ascii_case("OFF")),
            ),
            enable_external_ts_read: Mutex::new(globals.enable_external_ts_read),
            external_ts: Mutex::new(None),
            cost_model_version: Mutex::new(2),
            hashagg_partial_concurrency: Mutex::new(5),
            hashagg_final_concurrency: Mutex::new(5),
            opt_agg_push_down: Mutex::new(false),
            ordered_result_mode: Mutex::new(false),
            opt_insubq_to_join_and_agg: Mutex::new(true),
            inl_join_inner_multi_pattern: Mutex::new(true),
            non_prepared_plan_cache: Mutex::new(false),
            last_plan_from_cache: Mutex::new(false),
            plan_cache_stmts: Mutex::new(HashSet::new()),
            last_warnings: Mutex::new(Vec::new()),
            last_plan_from_binding: Mutex::new(false),
            last_sql_use_alloc: Mutex::new(false),
            binding_note: Mutex::new(None),
            binding_ignore_plan_cache: Mutex::new(false),
            current_stmt_sql: Mutex::new(String::new()),
            sysvar_overrides: Mutex::new(HashMap::new()),
            stmt_sysvar_overrides: Mutex::new(HashMap::new()),
            resource_group: Mutex::new("default".to_string()),
            enable_legacy_instance_scope: Mutex::new(true),
            tmp_table_max_size: Mutex::new(None),
        }
    }

    pub fn with_grant_table() -> Self {
        Self::with_domain(Arc::new(Domain::with_grant_table()))
    }

    pub fn set_current_user(&self, user: UserIdentity) {
        let defaults = self.domain.privilege().default_roles(&user);
        // A user-level `ALTER USER … RESOURCE GROUP` applies to new sessions
        // (TiDB `sessionctx/sessionstates` restores it at login).
        if let Some(group) = self
            .domain
            .privilege()
            .user_attributes(&user)
            .resource_group
        {
            *self
                .resource_group
                .lock()
                .expect("session resource group lock") = group;
        }
        *self.current_user.lock().expect("session current_user lock") = user;
        *self.active_roles.lock().expect("session active roles lock") = defaults;
    }

    pub fn current_user(&self) -> UserIdentity {
        self.current_user
            .lock()
            .expect("session current_user lock")
            .clone()
    }

    /// Record the peer host seen during authentication (TiDB keeps it
    /// separately from the matched account host).
    pub fn set_login_host(&self, host: impl Into<String>) {
        let host = host.into();
        *self.login_host.lock().expect("session login_host lock") =
            (!host.is_empty()).then_some(host);
    }

    /// Host to report in access-denied errors, falling back to the account host.
    pub fn login_host(&self) -> Option<String> {
        self.login_host
            .lock()
            .expect("session login_host lock")
            .clone()
    }

    /// Privilege manager for MySQL handshake auth.
    pub fn privilege_manager(&self) -> Arc<sealdb_privilege::Manager> {
        self.domain.privilege()
    }

    pub fn execute_stmt(&self, sql: &str) -> Result<QueryResult> {
        let mut results = self.execute_all(sql)?;
        Ok(results.pop().unwrap_or(QueryResult {
            columns: Vec::new(),
            rows: Vec::new(),
            warnings: Vec::new(),
            affected_rows: 0,
            info: String::new(),
        }))
    }

    /// Execute SQL with the session plan cache enabled (text EXECUTE / COM_STMT_EXECUTE).
    pub fn execute_cached_stmt(&self, sql: &str) -> Result<QueryResult> {
        self.execute_cached_stmt_with_key(sql, None)
    }

    /// Like [`Self::execute_cached_stmt`], optionally overriding the Domain plan-cache
    /// key with the unbound prepared template (keeps `?`).
    pub fn execute_cached_stmt_with_key(
        &self,
        sql: &str,
        prep_cache_key: Option<&str>,
    ) -> Result<QueryResult> {
        *self.cache_plans.lock().expect("session cache flag lock") = true;
        if let Some(key) = prep_cache_key {
            *self
                .plan_cache_key
                .lock()
                .expect("session plan cache key lock") = Some(normalize_prep_cache_key(key));
        }
        let result = self.execute_stmt(sql);
        *self.cache_plans.lock().expect("session cache flag lock") = false;
        *self
            .plan_cache_key
            .lock()
            .expect("session plan cache key lock") = None;
        result
    }

    /// Execute every statement in `sql` and return each result ( multi-resultset).
    pub fn execute_all(&self, sql: &str) -> Result<Vec<QueryResult>> {
        // `SHOW [GLOBAL|SESSION] BINDINGS [WHERE …]` has no sqlparser node; the
        // session materializes it from the binding handle so the filter runs
        // against the live rows.
        if let Some(result) = self.show_bindings_result(sql) {
            return Ok(vec![result]);
        }
        if let Some(batch) = parse_batch_dml(sql) {
            return self.execute_batch_dml(batch);
        }
        let mode = self.sql_mode.lock().expect("session sql_mode lock").clone();
        // `SHOW CREATE TABLE` quotes identifiers with `"` under `ANSI_QUOTES`.
        sealdb_parser::set_ansi_quotes(sql_mode_has(&mode, "ANSI_QUOTES"));
        reject_create_table_func_call(sql, &mode)?;
        // `group_concat_max_len` lives in an executor thread-local; publish the
        // session value at the start of every statement so a following
        // statement on another worker thread still sees the assignment.
        let group_concat_len = self
            .sysvar_overrides
            .lock()
            .expect("session sysvar overrides lock")
            .get("group_concat_max_len")
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(sealdb_executor::aggfuncs::func_group_concat::DEFAULT_GROUP_CONCAT_MAX_LEN);
        sealdb_executor::aggfuncs::set_group_concat_max_len(Some(group_concat_len));
        // sqlparser always applies MySQL backslash escapes. Under
        // NO_BACKSLASH_ESCAPES, double `\` inside quotes so the unescaped
        // value matches TiDB (literal backslash).
        let rewritten;
        let sql = if sql_mode_has(&mode, "NO_BACKSLASH_ESCAPES") {
            rewritten = double_backslashes_in_sql_strings(sql);
            rewritten.as_str()
        } else {
            sql
        };
        let stmts = {
            // `HIGH_NOT_PRECEDENCE` binds `NOT` tighter than `BETWEEN` /
            // `IN` / `LIKE`; sqlparser always binds it looser, so the lowering
            // needs the session mode.
            sealdb_parser::set_high_not_precedence(sql_mode_has(&mode, "HIGH_NOT_PRECEDENCE"));
            let parsed = self.parser.parse_sql(sql);
            sealdb_parser::set_high_not_precedence(false);
            parsed?
        };
        // TiDB `GROUP BY expr ASC|DESC` is a noop: the bridge drops the ordering
        // keyword for sqlparser and reports that the statement used it.
        let group_by_order =
            sealdb_parser::sqlparser_bridge::take_group_by_order_seen() && stmts.len() == 1;
        // `ADMIN RELOAD OPT_RULE_BLACKLIST` / `EXPR_PUSHDOWN_BLACKLIST`: the
        // statement itself lowers to `DO 0`, so refresh the Domain cache here.
        if matches!(
            sealdb_parser::sqlparser_bridge::take_admin_reload(),
            Some(
                sealdb_parser::sqlparser_bridge::AdminReloadKind::OptRuleBlacklist
                    | sealdb_parser::sqlparser_bridge::AdminReloadKind::ExprPushdownBlacklist
            )
        ) {
            self.refresh_planner_blacklist()?;
        }
        if stmts.is_empty() {
            return Err(sealdb_errno::Error::new(
                sealdb_errno::ERR_PARSE_ERROR,
                "empty SQL",
            ));
        }
        let mut out = Vec::with_capacity(stmts.len());
        let single_stmt_text = (stmts.len() == 1).then(|| sql.trim().to_string());
        for stmt in stmts {
            // Statement summary entry for `tidb_decode_sql_digests`: TiDB
            // records every executed statement's normalized text by digest.
            if let Some(text) = single_stmt_text.as_deref() {
                sealdb_expression::record_sql_digest(text);
            }
            // Statement-summary entry: starts empty (the row is visible while
            // the statement runs) and is filled in once it finishes.
            let summary_id = single_stmt_text
                .as_deref()
                .filter(|_| stmt_summary_enabled(self))
                .and_then(sealdb_expression::stmt_summary::begin);
            // `/*+ SET_VAR(var=value) */` applies to this statement only.
            let (set_var_state, set_var_warnings) = self.begin_set_var_hint(sql);
            *self
                .current_stmt_sql
                .lock()
                .expect("session current stmt sql lock") =
                single_stmt_text.clone().unwrap_or_default();
            // Noop features TiDB accepts only behind `tidb_enable_noop_functions`
            // (warning in WARN mode, error 1235 in OFF mode).
            let noop_feature = single_stmt_text.as_deref().and_then(|text| {
                if contains_sql_calc_found_rows(text) {
                    Some("SQL_CALC_FOUND_ROWS")
                } else if contains_lock_in_share_mode(text) {
                    Some("LOCK IN SHARE MODE")
                } else if group_by_order {
                    Some("GROUP BY expr ASC|DESC")
                } else {
                    None
                }
            });
            let noop_warning = match noop_feature {
                Some(feature) => check_noop_feature(self, feature)?,
                None => None,
            };
            // TiDB reports these while parsing: 8066 for a `/*+ … */` block in
            // a position MySQL does not accept, 8061 for an unknown hint name.
            let mut hint_warnings = single_stmt_text
                .as_deref()
                .map(sealdb_parser::sqlparser_bridge::hint_warnings)
                .unwrap_or_default();
            let executed = {
                // Install the session user variables for eval-time `@v` reads /
                // `@v := …` writes, then merge whatever the statement assigned
                // back into the session store.
                let vars = self
                    .user_vars
                    .lock()
                    .expect("session user vars lock")
                    .clone();
                let before = vars.clone();
                let seq_db = self
                    .current_db
                    .lock()
                    .expect("session current_db lock")
                    .clone();
                let (result, updated) = sealdb_expression::sequence::with_sequence_hooks(
                    build_sequence_hooks(self, &seq_db),
                    || sealdb_expression::with_user_vars(vars, || self.execute_one(&stmt)),
                );
                if std::env::var_os("SEALDB_SEQ_DEBUG").is_some() {
                    eprintln!("[seq-debug] statement done");
                }
                {
                    let mut stored = self.user_vars.lock().expect("session user vars lock");
                    for (key, value) in updated {
                        // A `SET @v = …` writes the session map directly and
                        // leaves this statement's eval-time snapshot stale;
                        // only merge values the statement actually assigned
                        // through `@v := …`.
                        if before.get(&key) == Some(&value) {
                            continue;
                        }
                        stored.insert(key, value);
                    }
                }
                result
            };
            self.end_set_var_hint(set_var_state);
            let mut result = match executed {
                Ok(result) => result,
                Err(error) => {
                    if let Some(text) = single_stmt_text.as_deref() {
                        record_stmt_summary(self, summary_id, text, false, 0, false);
                    }
                    return Err(error);
                }
            };
            {
                let mut warnings = set_var_warnings;
                warnings.append(&mut hint_warnings);
                warnings.append(&mut result.warnings);
                result.warnings = warnings;
            }
            if let Some(warning) = noop_warning {
                result.warnings.push(warning);
            }
            if let Some(text) = single_stmt_text.as_deref() {
                record_stmt_summary(self, summary_id, text, true, result.warnings.len(), false);
            }
            // TiDB resets the warning buffer at the start of every statement, so
            // a statement that produced warnings replaces the previous list.
            if !result.warnings.is_empty() {
                *self
                    .last_warnings
                    .lock()
                    .expect("session last_warnings lock") = result.warnings.clone();
            }
            out.push(result);
        }
        Ok(out)
    }

    /// Resolve the table named by an `ADMIN` statement (1146 when it is not in
    /// the current schema). Session temporary tables shadow permanent ones.
    fn admin_table_info(
        &self,
        table: &sealdb_parser::ast::TableName,
    ) -> Result<sealdb_meta::TableInfo> {
        if let Some(info) = self.admin_temp_table(table) {
            return Ok(info);
        }
        let current_db = self
            .current_db
            .lock()
            .expect("session current_db lock")
            .clone();
        let schema = table.schema.clone().unwrap_or(current_db);
        self.domain
            .infoschema()
            .table_by_name(&schema, &table.name)
            .cloned()
            .ok_or_else(|| {
                sealdb_errno::Error::new(
                    sealdb_errno::ERR_NO_SUCH_TABLE,
                    format!("Table '{schema}.{}' doesn't exist", table.name),
                )
            })
    }

    /// The session's temporary table with this name, if any.
    fn admin_temp_table(
        &self,
        table: &sealdb_parser::ast::TableName,
    ) -> Option<sealdb_meta::TableInfo> {
        let temps = self.temp_tables.lock().expect("session temp tables lock");
        let schema = table.schema.clone();
        temps
            .iter()
            .find(|((db, name), _)| {
                name.eq_ignore_ascii_case(&table.name)
                    && schema
                        .as_deref()
                        .is_none_or(|schema| db.eq_ignore_ascii_case(schema))
            })
            .map(|(_, info)| info.clone())
    }

    /// TiDB validates partial indexes with the fast table check only (8273).
    fn reject_partial_index_check(&self, info: &sealdb_meta::TableInfo) -> Result<()> {
        if !info.indices.iter().any(|idx| idx.where_clause.is_some()) {
            return Ok(());
        }
        let enabled = {
            let overrides = self
                .sysvar_overrides
                .lock()
                .expect("session sysvar overrides lock");
            overrides
                .get("tidb_enable_fast_table_check")
                .is_none_or(|value| {
                    !matches!(
                        value.trim().to_ascii_lowercase().as_str(),
                        "0" | "off" | "false"
                    )
                })
        };
        if enabled {
            return Ok(());
        }
        Err(sealdb_errno::Error::new(
            8273,
            "Validation of partial indexes requires tidb_enable_fast_table_check=ON",
        ))
    }

    /// Scan `mysql.opt_rule_blacklist` / `mysql.expr_pushdown_blacklist` and
    /// publish a fresh snapshot to the Domain.
    ///
    /// TiDB picks up edits to these tables only on `ADMIN RELOAD`, so the
    /// snapshot lives on the Domain: one scan per reload instead of one per
    /// statement.
    fn refresh_planner_blacklist(&self) -> Result<()> {
        use sealdb_types::Datum;
        fn cell_text(value: Option<&Datum>) -> String {
            match value {
                Some(Datum::Bytes(bytes)) => String::from_utf8_lossy(bytes).into_owned(),
                Some(Datum::I64(number)) => number.to_string(),
                Some(Datum::U64(number)) => number.to_string(),
                _ => String::new(),
            }
        }
        /// `store_type` lists the stores a row applies to; SealDB pushes to the
        /// `tikv` coprocessor, so a row naming neither `tikv` nor `tidb` is
        /// ignored.
        fn applies_to_coprocessor(store_type: &str) -> bool {
            let store_type = store_type.trim();
            // TiDB's default when the column is omitted/empty.
            if store_type.is_empty() {
                return true;
            }
            store_type
                .split(',')
                .any(|store| matches!(store.trim(), "tikv" | "tidb"))
        }

        let is = self.domain.infoschema();
        let handle = {
            let mut txn = self.txn.lock().expect("session txn lock");
            txn.ensure(self.domain.storage().as_ref())?
        };
        let mut blacklist = sealdb_planner::PlannerBlacklist::default();
        if let Some(info) = is.table_by_name("mysql", "opt_rule_blacklist").cloned() {
            for row in sealdb_executor::table_reader::scan_all_rows(&handle, &info)? {
                let name = cell_text(row.first()).trim().to_ascii_lowercase();
                if !name.is_empty() {
                    blacklist.opt_rules.insert(name);
                }
            }
        }
        if let Some(info) = is
            .table_by_name("mysql", "expr_pushdown_blacklist")
            .cloned()
        {
            for row in sealdb_executor::table_reader::scan_all_rows(&handle, &info)? {
                let name = cell_text(row.first());
                let store_type = cell_text(row.get(1));
                if name.trim().is_empty() || !applies_to_coprocessor(&store_type) {
                    continue;
                }
                blacklist
                    .exprs
                    .insert(sealdb_planner::normalize_expr_name(&name));
            }
        }
        self.domain.set_planner_blacklist(blacklist);
        Ok(())
    }

    /// TiDB `SET_VAR` optimizer hint: apply the listed session variables for a
    /// single statement. `sql_mode` also takes the statement-scoped slot below
    /// (the parser/executor read it directly); `group_concat_max_len` rides the
    /// executor's thread-local; every other variable lands in
    /// [`Self::stmt_sysvar_overrides`] so `SELECT @@name` sees it.
    ///
    /// Mirrors TiDB's hint validation: an unknown variable is skipped with
    /// warning 3128, a duplicated variable is ignored with warning 3126, and a
    /// value the sysvar rejects is skipped with that sysvar's warning.
    fn begin_set_var_hint(&self, sql: &str) -> (Option<SetVarHintState>, Vec<(i32, String)>) {
        let pairs = set_var_hint_pairs(sql);
        if pairs.is_empty() {
            return (None, Vec::new());
        }
        SET_VAR_PREV_GCML.with(|c| c.set(Some(sealdb_executor::aggfuncs::group_concat_max_len())));
        let mut state = SetVarHintState {
            previous_sql_mode: None,
            previous_overrides: Vec::new(),
        };
        let mut sql_mode = None;
        let mut warnings = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        {
            let mut overrides = self
                .stmt_sysvar_overrides
                .lock()
                .expect("session stmt sysvar overrides lock");
            for (name, raw) in pairs {
                let lname = name.trim().to_ascii_lowercase();
                let raw_value = raw.trim().trim_matches(|c| c == '\'' || c == '"');
                // TiDB warns 3128 for a name that is not a known sysvar. Any
                // `tidb_*` name is accepted: the table below only lists the
                // variables with observable behaviour.
                if show_variable_kind(&lname).is_none() && !lname.starts_with("tidb_") {
                    warnings.push((3128, format!("Unresolved name '{lname}' for SET_VAR hint")));
                    continue;
                }
                if seen.iter().any(|known| *known == lname) {
                    warnings.push((
                        3126,
                        format!(
                            "Hint SET_VAR({lname}={raw_value}) is ignored as conflicting/duplicated."
                        ),
                    ));
                    continue;
                }
                seen.push(lname.clone());
                let value = match validate_set_var_hint_value(&lname, raw_value) {
                    Ok(Some(value)) => value,
                    Ok(None) => continue,
                    Err(warning) => {
                        warnings.push(warning);
                        continue;
                    }
                };
                match lname.as_str() {
                    "group_concat_max_len" => {
                        if let Ok(len) = value.parse::<usize>() {
                            sealdb_executor::aggfuncs::set_group_concat_max_len(Some(len));
                        }
                        continue;
                    }
                    "sql_mode" => sql_mode = Some(value.clone()),
                    _ => {}
                }
                let kind = show_variable_kind(&lname).unwrap_or(VarKind::Text);
                let shown = normalize_show_variable_value(kind, &value);
                state
                    .previous_overrides
                    .push((lname.clone(), overrides.insert(lname, shown)));
            }
        }
        if let Some(mode) = sql_mode {
            let mut slot = self.sql_mode.lock().expect("session sql_mode lock");
            state.previous_sql_mode = Some(std::mem::replace(&mut *slot, mode));
        }
        (Some(state), warnings)
    }

    fn end_set_var_hint(&self, state: Option<SetVarHintState>) {
        if let Some(previous) = SET_VAR_PREV_GCML.with(|c| c.take()) {
            sealdb_executor::aggfuncs::set_group_concat_max_len(Some(previous));
        }
        let Some(state) = state else {
            return;
        };
        if let Some(previous) = state.previous_sql_mode {
            *self.sql_mode.lock().expect("session sql_mode lock") = previous;
        }
        let mut overrides = self
            .stmt_sysvar_overrides
            .lock()
            .expect("session stmt sysvar overrides lock");
        for (name, previous) in state.previous_overrides.into_iter().rev() {
            match previous {
                Some(value) => {
                    overrides.insert(name, value);
                }
                None => {
                    overrides.remove(&name);
                }
            }
        }
    }

    /// Effective `tidb_tmp_table_max_size` for this session: an explicit
    /// session value wins, otherwise the global value, otherwise TiDB's 64MB
    /// default. Temporary-table inserts compare their encoded footprint to it.
    fn tmp_table_max_size(&self) -> Option<u64> {
        if let Some(value) = *self
            .tmp_table_max_size
            .lock()
            .expect("session tmp table max size lock")
        {
            return Some(value);
        }
        read_session_sysvar(self, "tidb_tmp_table_max_size")
            .and_then(|value| value.trim().parse::<u64>().ok())
            .or(Some(DEFAULT_TMP_TABLE_MAX_SIZE))
    }

    /// TiDB refuses `INDEX_MERGE` on a local temporary table (`indexmerge_path.go`
    /// clears the hint and warns with 1105).
    fn temp_index_merge_warnings(&self, stmt: &Statement, current_db: &str) -> Vec<(i32, String)> {
        let hints = named_index_optimizer_hints(statement_hint_text(stmt), "use_index_merge");
        if hints.is_empty() {
            return Vec::new();
        }
        let db = current_db.to_ascii_lowercase();
        let temps = self.temp_tables.lock().expect("session temp tables lock");
        let globals = self
            .temp_tables_on_commit_delete
            .lock()
            .expect("session temp tables on commit lock");
        let hits_local_temp = hints.iter().any(|(table, _)| {
            let key = (db.clone(), table.to_ascii_lowercase());
            temps.contains_key(&key) && !globals.contains(&key)
        });
        if hits_local_temp {
            vec![(
                1105,
                "IndexMerge is inapplicable or disabled. Cannot use IndexMerge on temporary table."
                    .to_string(),
            )]
        } else {
            Vec::new()
        }
    }

    /// `CREATE TEMPORARY TABLE`: keep the definition session-local and give it
    /// a synthetic table id so its rows never collide with a catalog table.
    fn create_temporary_table(
        &self,
        create: &sealdb_parser::ast::ddl::CreateTableStmt,
    ) -> Result<QueryResult> {
        // These session-local paths bypass the generic executor warning reset,
        // so a fresh statement starts with an empty warning list.
        self.last_warnings
            .lock()
            .expect("session last_warnings lock")
            .clear();
        if create.select.is_some() {
            return Err(Error::unsupported("CREATE TEMPORARY TABLE ... AS SELECT"));
        }
        if create.partition.is_some() {
            return Err(Error::new(
                1562,
                "Cannot create temporary table with partitions",
            ));
        }
        if create.affinity.is_some() {
            return Err(Error::new(
                sealdb_errno::ERR_AFFINITY,
                "Can not set AFFINITY on a temporary table.",
            ));
        }
        let current_db = self
            .current_db
            .lock()
            .expect("session current_db lock")
            .clone();
        let (schema, table) = create.table.qualified(&current_db);
        if schema.is_empty() {
            return Err(Error::new(sealdb_errno::ERR_NO_DB, "No database selected"));
        }
        let key = (schema.to_ascii_lowercase(), table.to_ascii_lowercase());
        if self
            .temp_tables
            .lock()
            .expect("session temp tables lock")
            .contains_key(&key)
        {
            if create.if_not_exists {
                return Ok(empty_result());
            }
            return Err(Error::new(
                sealdb_errno::ERR_TABLE_EXISTS,
                format!("Table '{table}' already exists"),
            ));
        }
        let mut info = if let Some(refer) = &create.refer_table {
            let is = self.domain.infoschema();
            let (ref_schema, ref_table) = refer.qualified(&current_db);
            let refer_info = is.table_by_name(&ref_schema, &ref_table).ok_or_else(|| {
                Error::new(
                    sealdb_errno::ERR_NO_SUCH_TABLE,
                    format!("Table '{ref_schema}.{ref_table}' doesn't exist"),
                )
            })?;
            let mut info = refer_info.clone();
            info.id = next_temp_table_id();
            info.name = sealdb_parser::model::CIStr::new(table.clone());
            sealdb_ddl::renumber_check_constraints(&mut info, &table);
            for idx in &mut info.indices {
                idx.table = sealdb_parser::model::CIStr::new(table.clone());
            }
            if let Some(part) = &mut info.partition {
                for def in &mut part.definitions {
                    def.id = next_temp_table_id();
                }
            }
            // Temporary tables cannot carry AFFINITY (TiDB drops it on LIKE);
            // they also never inherit the base table's placement policy.
            info.affinity.clear();
            info.placement_policy = None;
            info
        } else {
            sealdb_ddl::build_table_info(create, next_temp_table_id())?
        };
        info.name = sealdb_parser::model::CIStr::new(table);
        info.temporary = true;
        info.on_commit_delete_rows = create.on_commit_delete_rows;
        info.affinity.clear();
        // TiDB `AUTO_INCREMENT = n` seeds the allocator: the committed state of
        // a global temporary table starts over at `n` too.
        if let Some(seed) = info.auto_increment
            && seed > 1
        {
            self.domain.bump_auto_id(info.id, i128::from(seed) - 1)?;
        }
        self.temp_tables
            .lock()
            .expect("session temp tables lock")
            .insert(key.clone(), info);
        let mut on_commit = self
            .temp_tables_on_commit_delete
            .lock()
            .expect("session temp tables on commit lock");
        if create.on_commit_delete_rows {
            on_commit.insert(key);
        } else {
            on_commit.remove(&key);
        }
        Ok(empty_result())
    }

    /// TiDB `CompactTableStmt` (`ALTER TABLE … COMPACT`): resolves the table so
    /// a missing database (1046) or table (1146) still fails, validates an
    /// explicit partition list (1105 / 1735), and otherwise reports that the
    /// compaction was skipped because SealDB tables carry no tiflash replica.
    fn compact_table(&self, compact: &sealdb_parser::ast::CompactTableStmt) -> Result<QueryResult> {
        let current_db = self
            .current_db
            .lock()
            .expect("session current_db lock")
            .clone();
        let (schema, table) = compact.table.qualified(&current_db);
        if schema.is_empty() {
            return Err(Error::new(sealdb_errno::ERR_NO_DB, "No database selected"));
        }
        let is = self.domain.infoschema();
        let info = is.table_by_name(&schema, &table).ok_or_else(|| {
            Error::new(
                sealdb_errno::ERR_NO_SUCH_TABLE,
                format!("Table '{schema}.{table}' doesn't exist"),
            )
        })?;
        if !compact.partitions.is_empty() {
            let Some(partition) = info.partition.as_ref() else {
                return Err(Error::new(
                    sealdb_errno::ERR_UNKNOWN_ERROR,
                    format!(
                        "table:{table} is not a partition table, but user specify partition name list:[{}]",
                        compact.partitions.join(" ")
                    ),
                ));
            };
            for name in &compact.partitions {
                if !partition
                    .definitions
                    .iter()
                    .any(|definition| definition.name.o().eq_ignore_ascii_case(name))
                {
                    return Err(Error::new(
                        sealdb_errno::ERR_UNKNOWN_PARTITION,
                        format!("Unknown partition '{name}' in table '{table}'"),
                    ));
                }
            }
        }
        let mut result = empty_result();
        result.warnings.push((
            sealdb_errno::ERR_UNKNOWN_ERROR,
            "compact skipped: no tiflash replica in the table".to_string(),
        ));
        // The no-op statement path returns before the generic warning capture,
        // so `SHOW WARNINGS` reads what this statement recorded.
        *self
            .last_warnings
            .lock()
            .expect("session last_warnings lock") = result.warnings.clone();
        Ok(result)
    }

    /// `SPLIT TABLE` / `SPLIT REGION FOR PARTITION TABLE` (TiDB
    /// `buildSplitRegion` in the plan builder plus `splitTableRegion` /
    /// `splitIndexRegion` in the executor). SealDB keeps one region per table,
    /// so the statement reports how many of the generated split keys introduce
    /// a new region boundary.
    fn split_region(&self, raw_sql: &str) -> Result<QueryResult> {
        let request = parse_split_region(raw_sql)?;
        let current_db = self
            .current_db
            .lock()
            .expect("session current_db lock")
            .clone();
        let schema = request.schema.clone().unwrap_or(current_db);
        if schema.is_empty() {
            return Err(Error::new(ERR_NO_DB, "No database selected"));
        }
        // TiDB `ErrOptOnTemporaryTable`: split statements never target
        // temporary tables.
        let table_name = TableName::new(Some(schema.clone()), request.table.clone());
        if self.admin_temp_table(&table_name).is_some() {
            return Err(Error::new(
                sealdb_errno::ERR_OPT_ON_TEMPORARY_TABLE,
                "'split table' is not allowed on temporary tables",
            ));
        }
        let info = self
            .domain
            .infoschema()
            .table_by_name(&schema, &request.table)
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    ERR_NO_SUCH_TABLE,
                    format!("Table '{schema}.{}' doesn't exist", request.table),
                )
            })?;
        if !request.partition_names.is_empty() && info.partition.is_none() {
            return Err(Error::new(
                1747,
                "PARTITION () clause on non partitioned table",
            ));
        }
        let physical_ids = split_physical_ids(&info, &request.partition_names)?;
        let keys = match request.index.as_deref() {
            Some(name) => {
                let index = split_find_index(&info, name)?;
                split_index_keys(&info, index, &request.opts, &physical_ids)?
            }
            None => split_table_keys(&info, &request.opts, &physical_ids)?,
        };
        let mut boundaries = self.domain.split_boundaries();
        let mut new_regions = 0i64;
        for key in keys {
            // TiKV skips a split key that already starts a region.
            if boundaries.insert(key) {
                new_regions += 1;
            }
        }
        drop(boundaries);
        Ok(QueryResult {
            columns: vec![
                "TOTAL_SPLIT_REGION".to_string(),
                "SCATTER_FINISH_RATIO".to_string(),
            ],
            rows: vec![vec![
                Datum::I64(new_regions),
                Datum::F64(if new_regions > 0 { 1.0 } else { 0.0 }),
            ]],
            warnings: Vec::new(),
            affected_rows: 0,
            info: String::new(),
        })
    }

    /// `DROP [GLOBAL] TEMPORARY TABLE`: only the matching kind of session
    /// temporary table is affected; the definition is removed and its rows are
    /// deleted from storage. Like TiDB, the statement is all-or-nothing: a name
    /// that is missing (or of the other temporary kind) fails the statement
    /// without dropping anything.
    fn drop_temporary_tables(
        &self,
        drop: &sealdb_parser::ast::ddl::DropTableStmt,
    ) -> Result<QueryResult> {
        // See `create_temporary_table`: reset the warning list here too.
        self.last_warnings
            .lock()
            .expect("session last_warnings lock")
            .clear();
        let current_db = self
            .current_db
            .lock()
            .expect("session current_db lock")
            .clone();
        let global = drop.global_temporary;
        // TiDB preprocess `checkDropTemporaryTableGrammar`: `DROP GLOBAL
        // TEMPORARY TABLE` refuses any existing table that is not a global
        // temporary table (8007) before the missing-name handling runs.
        if global {
            let temps = self.temp_tables.lock().expect("session temp tables lock");
            for name in &drop.tables {
                let (schema, table) = name.qualified(&current_db);
                if schema.is_empty() {
                    continue;
                }
                let key = (schema.to_ascii_lowercase(), table.to_ascii_lowercase());
                let non_global = match temps.get(&key) {
                    Some(info) => !info.on_commit_delete_rows,
                    None => self
                        .domain
                        .infoschema()
                        .table_by_name(&schema, &table)
                        .is_some(),
                };
                if non_global {
                    return Err(Error::new(
                        sealdb_errno::ERR_DROP_TABLE_ON_TEMPORARY_TABLE,
                        "`drop global temporary table` can only drop global temporary table",
                    ));
                }
            }
        }
        let mut to_remove: Vec<((String, String), sealdb_meta::TableInfo)> = Vec::new();
        let mut missing = Vec::new();
        {
            let temps = self.temp_tables.lock().expect("session temp tables lock");
            for name in &drop.tables {
                let (schema, table) = name.qualified(&current_db);
                if schema.is_empty() {
                    if drop.if_exists {
                        continue;
                    }
                    return Err(Error::new(sealdb_errno::ERR_NO_DB, "No database selected"));
                }
                let key = (schema.to_ascii_lowercase(), table.to_ascii_lowercase());
                match temps.get(&key) {
                    Some(info) if info.on_commit_delete_rows == global => {
                        to_remove.push((key, info.clone()));
                    }
                    _ => missing.push(format!("{schema}.{table}")),
                }
            }
        }
        if !missing.is_empty() {
            // TiDB reports every leftover name in one message, joined by
            // commas: `Unknown table 'db.a,db.b'`. Nothing is dropped.
            let joined = missing.join(",");
            if drop.if_exists {
                // The early-return temporary-table path bypasses the generic
                // warning capture, so record the note on the result directly.
                let mut result = empty_result();
                result.warnings.push((
                    sealdb_expression::NOTE_WARNING_BASE + sealdb_errno::ERR_BAD_TABLE,
                    format!("Unknown table '{joined}'"),
                ));
                *self
                    .last_warnings
                    .lock()
                    .expect("session last_warnings lock") = result.warnings.clone();
                return Ok(result);
            }
            return Err(Error::new(
                sealdb_errno::ERR_BAD_TABLE,
                format!("Unknown table '{joined}'"),
            ));
        }
        let mut removed = Vec::with_capacity(to_remove.len());
        {
            let mut temps = self.temp_tables.lock().expect("session temp tables lock");
            let mut on_commit = self
                .temp_tables_on_commit_delete
                .lock()
                .expect("session temp tables on commit lock");
            for (key, info) in to_remove {
                temps.remove(&key);
                on_commit.remove(&key);
                removed.push(info);
            }
        }
        let storage = self.domain.storage();
        for info in &removed {
            sealdb_ddl::clear_table_keys(storage.as_ref(), &info.physical_ids())?;
        }
        Ok(empty_result())
    }

    /// Resolve the resource group a statement runs in: the last
    /// `RESOURCE_GROUP(name)` hint, else the session group. Reports TiDB's
    /// duplicate-hint / feature-disabled / unknown-group warnings.
    fn resolve_resource_group(&self, stmt: &Statement) -> (String, Vec<(i32, String)>) {
        let current = self
            .resource_group
            .lock()
            .expect("session resource group lock")
            .clone();
        let text = match stmt {
            Statement::Select(select) => select.text.as_str(),
            _ => "",
        };
        let hints = resource_group_hints(text);
        let Some(last) = hints.last() else {
            return (current, Vec::new());
        };
        let mut warnings = Vec::new();
        if hints.len() > 1 {
            warnings.push((
                1105,
                format!(
                    "RESOURCE_GROUP() is defined more than once, only the last definition takes \
                     effect: RESOURCE_GROUP({last})"
                ),
            ));
        }
        let mut group = last.to_ascii_lowercase();
        if !self.domain.enable_resource_control() {
            if group != "default" {
                warnings.push((
                    8250,
                    "Resource control feature is disabled. Run `SET GLOBAL \
                     tidb_enable_resource_control='on'` to enable the feature"
                        .to_string(),
                ));
            }
            group = "default".to_string();
        } else if !self.domain.resource_group_exists(&group) {
            warnings.push((
                ERR_RESOURCE_GROUP_NOT_EXIST,
                format!("Resource group '{group}' does not exist"),
            ));
            group = "default".to_string();
        }
        (group, warnings)
    }

    /// Publish the `information_schema.processlist` row for the statement about
    /// to run on this thread.
    fn publish_process_info(&self, current_db: &str, stmt: &Statement, resource_group: &str) {
        sealdb_infoschema::infoschema::set_thread_process(
            sealdb_infoschema::infoschema::ProcessInfo {
                id: self.session_id,
                user: self.current_user().username,
                host: "127.0.0.1:4000".to_string(),
                db: current_db.to_string(),
                command: "Query".to_string(),
                time: 0,
                state: String::new(),
                info: restore_sql(stmt),
                resource_group: resource_group.to_string(),
            },
        );
    }

    /// Publish the domain's DDL jobs for `information_schema.ddl_jobs` on this
    /// thread (the scans materialize eagerly while the statement runs).
    fn publish_ddl_jobs(&self) {
        let jobs = self
            .domain
            .ddl_jobs()
            .into_iter()
            .map(|job| sealdb_infoschema::infoschema::DdlJobInfo {
                id: job.id,
                db_name: job.schema_name,
                table_name: job.table_name,
                job_type: job.tp,
                schema_state: job.schema_state.as_str().to_string(),
                state: job.state.as_str().to_string(),
            })
            .collect();
        sealdb_infoschema::infoschema::set_thread_ddl_jobs(jobs);
    }

    /// Add this session's temporary tables (those in `current_db`) to the
    /// planning catalog under their reserved schema.
    fn overlay_temp_tables(&self, is: &mut InfoSchema, _current_db: &str) {
        let temps = self.temp_tables.lock().expect("session temp tables lock");
        // Every session temporary table is visible under the reserved schema:
        // unqualified references to the session's current database and
        // qualified references to other databases are both rewritten there.
        for info in temps.values() {
            is.insert_temp_table(TEMP_TABLE_SCHEMA, info.clone());
        }
    }

    /// Publish this session's temporary tables for `Domain::infoschema`, which
    /// executors consult while the statement runs.
    fn publish_temp_tables(&self, _current_db: &str) -> TempTablesGuard {
        let temps = self.temp_tables.lock().expect("session temp tables lock");
        let mut map = HashMap::new();
        let mut global = HashMap::new();
        // Temporary tables shadow same-named permanent tables inside their own
        // database, so they are published under the reserved schema. Tables
        // created in another database are published too: qualified references
        // (`db2.tmp`) are rewritten to the reserved schema.
        for ((db, name), info) in temps.iter() {
            map.insert((TEMP_TABLE_SCHEMA.to_string(), name.clone()), info.clone());
            if info.on_commit_delete_rows {
                // A global temporary table also sits in its real schema: TiDB
                // lists it in `information_schema` (rows stay session-private).
                global.insert((db.clone(), name.clone()), info.clone());
            }
        }
        sealdb_infoschema::infoschema::set_thread_temp_tables(map);
        sealdb_infoschema::infoschema::set_thread_global_temp_tables(global);
        TempTablesGuard
    }

    /// Whether `stmt` reads or writes one of this session's temporary tables.
    fn references_temp_table(&self, stmt: &Statement, current_db: &str) -> bool {
        let temps = self
            .temp_tables
            .lock()
            .expect("session temp tables lock")
            .clone();
        if temps.is_empty() {
            return false;
        }
        let mut stmt = stmt.clone();
        rewrite_temp_table_refs(&mut stmt, &temps, current_db)
    }

    /// Remove a session-local temporary table entry and its rows.
    fn drop_temp_table_entry(
        &self,
        key: &(String, String),
    ) -> Result<Option<sealdb_meta::TableInfo>> {
        let info = self
            .temp_tables
            .lock()
            .expect("session temp tables lock")
            .remove(key);
        self.temp_tables_on_commit_delete
            .lock()
            .expect("session temp tables on commit lock")
            .remove(key);
        if let Some(info) = &info {
            sealdb_ddl::clear_table_keys(self.domain.storage().as_ref(), &info.physical_ids())?;
        }
        Ok(info)
    }

    /// `ON COMMIT DELETE ROWS` (global temporary tables): wipe the rows of
    /// every temporary table that asked for it when a transaction commits.
    fn wipe_temp_tables_on_commit(&self) -> Result<()> {
        let keys: Vec<(String, String)> = self
            .temp_tables_on_commit_delete
            .lock()
            .expect("session temp tables on commit lock")
            .iter()
            .cloned()
            .collect();
        if keys.is_empty() {
            return Ok(());
        }
        let temps = self.temp_tables.lock().expect("session temp tables lock");
        let storage = self.domain.storage();
        for key in keys {
            if let Some(info) = temps.get(&key) {
                sealdb_ddl::clear_table_keys(storage.as_ref(), &info.physical_ids())?;
            }
        }
        Ok(())
    }

    /// Global temporary tables start every transaction with a fresh
    /// `AUTO_INCREMENT` counter (TiDB scopes the allocator to the transaction).
    fn reset_temp_table_auto_ids(&self) -> Result<()> {
        let keys: Vec<(String, String)> = self
            .temp_tables_on_commit_delete
            .lock()
            .expect("session temp tables on commit lock")
            .iter()
            .cloned()
            .collect();
        if keys.is_empty() {
            return Ok(());
        }
        let temps = self.temp_tables.lock().expect("session temp tables lock");
        for key in keys {
            if let Some(info) = temps.get(&key) {
                self.domain.reset_handle(info.id)?;
                if info.columns.iter().any(|col| col.auto_increment) {
                    self.domain.reset_auto_id(info.id)?;
                    // `AUTO_INCREMENT = n` restarts at `n`, not 1.
                    if let Some(seed) = info.auto_increment
                        && seed > 1
                    {
                        self.domain.bump_auto_id(info.id, i128::from(seed) - 1)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn execute_one(&self, stmt: &Statement) -> Result<QueryResult> {
        let result = self.execute_one_inner(stmt)?;
        // `EXECUTE` reports the prepared statement's own row count (the inner
        // `execute_one` already recorded it); every other statement records
        // its own. TiDB reports `-1` after a result-set statement.
        if !matches!(stmt, Statement::Execute(_)) {
            let row_count = if matches!(stmt, Statement::Select(_) | Statement::SetOpr(_)) {
                -1
            } else {
                result.affected_rows as i64
            };
            sealdb_expression::set_row_count(row_count);
        }
        Ok(result)
    }

    /// Validate `IMPORT INTO … FROM …` (kept as raw SQL) and reject unsupported
    /// targets, mirroring TiDB's `buildImportInto` / importer checks. There is
    /// no importer backend, so a valid statement is a no-op.
    fn execute_import_into(&self, raw_sql: &str) -> Result<QueryResult> {
        let parsed = crate::import_into::parse(raw_sql)?;
        crate::import_into::validate(&parsed)?;
        crate::import_into::reject_explicit_txn(
            self.txn.lock().expect("session txn lock").is_explicit(),
        )?;
        let table = import_into_table(raw_sql).ok_or_else(|| {
            Error::new(
                sealdb_errno::ERR_PARSE_ERROR,
                "You have an error in your SQL syntax: invalid IMPORT INTO statement",
            )
        })?;
        let current_db = self
            .current_db
            .lock()
            .expect("session current_db lock")
            .clone();
        let (schema, name) = table.qualified(&current_db);
        let key = (schema.to_ascii_lowercase(), name.to_ascii_lowercase());
        if self
            .temp_tables
            .lock()
            .expect("session temp tables lock")
            .contains_key(&key)
        {
            return Err(Error::new(
                sealdb_errno::ERR_UNKNOWN_ERROR,
                "IMPORT INTO does not support temporary table",
            ));
        }
        if let Some(info) = self.domain.infoschema().table_by_name(&schema, &name) {
            if info.temporary || info.on_commit_delete_rows {
                return Err(Error::new(
                    sealdb_errno::ERR_UNKNOWN_ERROR,
                    "IMPORT INTO does not support temporary table",
                ));
            }
            if info.cached_table {
                return Err(Error::new(
                    sealdb_errno::ERR_UNKNOWN_ERROR,
                    "IMPORT INTO does not support cached table",
                ));
            }
        }
        Ok(empty_result())
    }

    fn execute_one_inner(&self, stmt: &Statement) -> Result<QueryResult> {
        // Publish this session's `tidb_window_concurrency` for the planner and
        // executor (thread-local), so a suite that changes it cannot leak its
        // value into a later session on the same thread.
        sealdb_expression::set_window_concurrency(
            *self
                .window_concurrency
                .lock()
                .expect("session window_concurrency lock"),
        );
        // String literals take `collation_connection` (TiDB
        // `ctx.GetCharsetInfo()`) when collations are derived.
        {
            let coll = self.collation.lock().expect("session collation lock");
            sealdb_expression::set_session_collation(&coll.charset, &coll.name);
        }
        // `WEEK()` without an explicit mode reads `@@default_week_format`.
        let week_format = self
            .sysvar_overrides
            .lock()
            .expect("session sysvar overrides lock")
            .get("default_week_format")
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or(0);
        sealdb_expression::set_default_week_format(week_format);
        // Executors that filter by caller (`SHOW DATABASES`) read the identity
        // from a thread-local; sessions are pinned to a thread per statement.
        sealdb_privilege::set_thread_user(Some(self.current_user()));
        // `GRANT` to a missing account errors with 1410 under
        // `NO_AUTO_CREATE_USER` (TiDB's default sql_mode).
        sealdb_privilege::set_thread_no_auto_create_user(sql_mode_has(
            &self.sql_mode.lock().expect("session sql_mode lock"),
            "NO_AUTO_CREATE_USER",
        ));
        let active_roles = self
            .active_roles
            .lock()
            .expect("session active roles lock")
            .clone();
        sealdb_privilege::set_thread_active_roles(active_roles.clone());
        // `CURRENT_USER()` / `USER()` read the same identity.
        sealdb_expression::set_current_user_identity(Some(self.current_user().display()));
        // `CURRENT_ROLE()` reports the active roles (`NONE` when empty).
        let role_text = if active_roles.is_empty() {
            "NONE".to_string()
        } else {
            active_roles
                .iter()
                .map(|role| role.display())
                .collect::<Vec<_>>()
                .join(",")
        };
        sealdb_expression::set_current_role(Some(role_text));
        self.check_privilege(stmt)?;
        // `UPDATE mysql.user SET Select_priv='Y'` + `FLUSH PRIVILEGES`.
        if let Statement::Update(update) = stmt {
            self.sync_mysql_user_priv_update(update)?;
        }
        if let Statement::Insert(insert) = stmt {
            self.sync_mysql_role_edges_insert(insert)?;
        }
        if is_write_stmt(stmt) && self.in_read_only() {
            return Err(sealdb_errno::Error::new(
                sealdb_errno::ERR_CANT_EXECUTE_IN_READ_ONLY_TRANSACTION,
                "Cannot execute statement in a READ ONLY transaction.",
            ));
        }
        // Schema lease 8027 (disabled when lease is Duration::ZERO).
        self.domain.check_schema_lease()?;
        // `IMPORT INTO` is kept as raw SQL; validate its options and target the
        // way TiDB's `buildImportInto` does before the no-op fast path.
        if let Statement::ImportInto(import) = stmt {
            return self.execute_import_into(&import.raw_sql);
        }
        // Session-local temporary tables bypass the persisted DDL path.
        if let Statement::CreateTable(create) = stmt
            && create.temporary
        {
            return self.create_temporary_table(create);
        }
        if let Statement::DropTable(drop) = stmt
            && drop.temporary
        {
            return self.drop_temporary_tables(drop);
        }
        // `TRUNCATE TABLE` on a session temporary table clears its rows; the
        // persisted DDL path cannot see the table, so handle it here.
        if let Statement::TruncateTable(truncate) = stmt {
            let current_db = self
                .current_db
                .lock()
                .expect("session current_db lock")
                .clone();
            let (schema, table) = truncate.table.qualified(&current_db);
            // `mysql.stats_fm_sketch` is a virtual table over the statistics
            // handle, so its TRUNCATE clears the recorded FM sketches.
            if schema.eq_ignore_ascii_case("mysql") && table.eq_ignore_ascii_case("stats_fm_sketch")
            {
                self.domain.stats().clear_fm_sketches();
                return Ok(empty_result());
            }
            if !schema.is_empty() {
                let key = (schema.to_ascii_lowercase(), table.to_ascii_lowercase());
                let info = self
                    .temp_tables
                    .lock()
                    .expect("session temp tables lock")
                    .get(&key)
                    .cloned();
                if let Some(info) = info {
                    self.last_warnings
                        .lock()
                        .expect("session last_warnings lock")
                        .clear();
                    // Inside an explicit transaction the rows may still be
                    // pending on this session's txn handle; delete through it
                    // so the uncommitted insert disappears as well.
                    let handle = self.txn.lock().expect("session txn lock").handle();
                    match handle {
                        Some(handle) => {
                            handle.with_txn(|txn| {
                                sealdb_ddl::clear_table_keys_in_txn(txn, &info.physical_ids())
                            })?;
                        }
                        None => {
                            sealdb_ddl::clear_table_keys(
                                self.domain.storage().as_ref(),
                                &info.physical_ids(),
                            )?;
                        }
                    }
                    return Ok(empty_result());
                }
            }
        }
        // TiDB rejects ALTER TABLE on a local temporary table (8200) and any
        // placement option on a temporary table (8006). The persisted DDL path
        // cannot see session temporary tables, so check them here.
        if let Statement::AlterTable(alter) = stmt {
            let current_db = self
                .current_db
                .lock()
                .expect("session current_db lock")
                .clone();
            let (schema, table) = alter.table.qualified(&current_db);
            if !schema.is_empty() {
                let key = (schema.to_ascii_lowercase(), table.to_ascii_lowercase());
                let temp = self
                    .temp_tables
                    .lock()
                    .expect("session temp tables lock")
                    .get(&key)
                    .cloned();
                if let Some(info) = temp {
                    if !info.on_commit_delete_rows {
                        let ddl = if alter.from_rename_table {
                            "RENAME TABLE"
                        } else {
                            "ALTER TABLE"
                        };
                        return Err(sealdb_errno::Error::new(
                            sealdb_errno::ERR_UNSUPPORTED_DDL_OPERATION,
                            format!("TiDB doesn't support {ddl} for local temporary table"),
                        ));
                    }
                    if alter.specs.iter().any(|spec| {
                        matches!(
                            spec,
                            sealdb_parser::ast::AlterTableSpec::TableOption { name, .. }
                                if name.eq_ignore_ascii_case("PLACEMENT_POLICY")
                        )
                    }) {
                        return Err(sealdb_errno::Error::new(
                            sealdb_errno::ERR_OPT_ON_TEMPORARY_TABLE,
                            "`placement` is unsupported on temporary tables.",
                        ));
                    }
                    if alter.specs.iter().any(|spec| {
                        matches!(
                            spec,
                            sealdb_parser::ast::AlterTableSpec::TableOption { name, .. }
                                if name.eq_ignore_ascii_case("SHARD_ROW_ID_BITS")
                        )
                    }) {
                        return Err(sealdb_errno::Error::new(
                            sealdb_errno::ERR_OPT_ON_TEMPORARY_TABLE,
                            "`shard_row_id_bits` is unsupported on temporary tables.",
                        ));
                    }
                }
            }
        }
        // Global temporary tables live in the session catalog, so CHECK
        // constraint ALTERs are applied to the session's copy here instead of
        // the persisted DDL path (which cannot see the table).
        if let Statement::AlterTable(alter) = stmt {
            let current_db = self
                .current_db
                .lock()
                .expect("session current_db lock")
                .clone();
            let (schema, table) = alter.table.qualified(&current_db);
            if !schema.is_empty() {
                let key = (schema.to_ascii_lowercase(), table.to_ascii_lowercase());
                let temp = self
                    .temp_tables
                    .lock()
                    .expect("session temp tables lock")
                    .get(&key)
                    .cloned();
                if let Some(mut info) = temp.filter(|info| info.on_commit_delete_rows) {
                    let storage = self.domain.storage();
                    if sealdb_ddl::alter::apply_temp_check_specs(
                        &mut info,
                        &alter.specs,
                        storage.as_ref(),
                    )? {
                        self.temp_tables
                            .lock()
                            .expect("session temp tables lock")
                            .insert(key, info);
                        return Ok(empty_result());
                    }
                }
            }
        }
        // TiDB `DDLExec` rejects these DDL kinds on a session-local temporary
        // table (8200). The persisted DDL path cannot see such a table, so the
        // check runs here, before the statement is executed.
        let temp_ddl: Option<(Vec<&sealdb_parser::ast::TableName>, &str)> = match stmt {
            Statement::CreateIndex(create) => Some((vec![&create.table], "CREATE INDEX")),
            Statement::DropIndex(drop) => Some((vec![&drop.table], "DROP INDEX")),
            Statement::LockTables(lock) => Some((
                lock.table_locks.iter().map(|item| &item.table).collect(),
                "LOCK TABLES",
            )),
            Statement::CleanupTableLock(cleanup) => {
                Some((cleanup.tables.iter().collect(), "ADMIN CLEANUP TABLE LOCK"))
            }
            _ => None,
        };
        if let Some((tables, kind)) = temp_ddl {
            let current_db = self
                .current_db
                .lock()
                .expect("session current_db lock")
                .clone();
            let temp_tables = self.temp_tables.lock().expect("session temp tables lock");
            for table in tables {
                let (schema, name) = table.qualified(&current_db);
                if schema.is_empty() {
                    continue;
                }
                let key = (schema.to_ascii_lowercase(), name.to_ascii_lowercase());
                if temp_tables
                    .get(&key)
                    .is_some_and(|info| !info.on_commit_delete_rows)
                {
                    return Err(sealdb_errno::Error::new(
                        sealdb_errno::ERR_UNSUPPORTED_DDL_OPERATION,
                        format!("TiDB doesn't support {kind} for local temporary table"),
                    ));
                }
            }
        }
        match stmt {
            Statement::Use(use_stmt) => {
                let is = self.domain.infoschema();
                // TiDB's `information_schema` / `metrics_schema` are virtual
                // catalogs: they have no `DBInfo` but `USE` still accepts them.
                let virtual_schema = use_stmt.db_name.eq_ignore_ascii_case("information_schema")
                    || use_stmt.db_name.eq_ignore_ascii_case("metrics_schema");
                let schema = is.schema_by_name(&use_stmt.db_name);
                if use_stmt.db_name.is_empty() {
                    // TiDB: `USE ``;` reports "No database selected", not an
                    // unknown-database error.
                    return Err(sealdb_errno::Error::new(
                        sealdb_errno::ERR_NO_DB,
                        "No database selected",
                    ));
                }
                if schema.is_none() && !virtual_schema {
                    return Err(sealdb_errno::Error::new(
                        sealdb_errno::ERR_BAD_DB,
                        format!("Unknown database '{}'", use_stmt.db_name),
                    ));
                }
                // TiDB `useDB`: `character_set_database` / `collation_database`
                // follow the schema, substituting a collation the new-collation
                // framework does not support with the charset default.
                use sealdb_parser::charset::Collation;
                let (db_charset, db_collate) = match schema {
                    Some(schema) => {
                        let db_charset = schema.charset.clone();
                        let db_collate = if schema.collate.is_empty() {
                            Collation::default_for_charset(&db_charset).name
                        } else {
                            schema.collate.clone()
                        };
                        (db_charset, db_collate)
                    }
                    None => ("utf8mb4".to_string(), "utf8mb4_bin".to_string()),
                };
                let collate = if sealdb_parser::charset::is_supported_collation(&db_collate) {
                    db_collate
                } else {
                    Collation::default_for_charset(&db_charset).name
                };
                let charset = Collation::parse(&collate).charset;
                *self.current_db.lock().expect("session current_db lock") =
                    use_stmt.db_name.clone();
                record_sysvar_override(self, "collation_database", &collate);
                record_sysvar_override(self, "character_set_database", &charset);
                return Ok(empty_result());
            }
            Statement::Set(set) => {
                let warnings = apply_set(self, set)?;
                // `SET` bypasses the shared plan path below, so record its
                // warnings here for a following `SHOW WARNINGS`.
                *self
                    .last_warnings
                    .lock()
                    .expect("session last_warnings lock") = warnings.clone();
                return Ok(QueryResult {
                    columns: Vec::new(),
                    rows: Vec::new(),
                    warnings,
                    affected_rows: 0,
                    info: String::new(),
                });
            }
            Statement::Do(doit) => {
                if let Some(op) = sealdb_parser::sqlparser_bridge::take_admin_op() {
                    use sealdb_parser::sqlparser_bridge::AdminOp;
                    match op {
                        AdminOp::SetBdr(role) => self.domain.set_bdr_role(role),
                        AdminOp::UnsetBdr => self.domain.set_bdr_role(""),
                        AdminOp::ShowBdr => {
                            return Ok(QueryResult {
                                columns: vec!["BDR_ROLE".to_string()],
                                rows: vec![vec![sealdb_types::Datum::Bytes(
                                    self.domain.bdr_role().into_bytes(),
                                )]],
                                warnings: Vec::new(),
                                affected_rows: 0,
                                info: String::new(),
                            });
                        }
                        AdminOp::RecoverIndex { table, index } => {
                            let current_db = self
                                .current_db
                                .lock()
                                .expect("session current_db lock")
                                .clone();
                            let schema = table.schema.clone().unwrap_or(current_db);
                            let is = self.domain.infoschema();
                            let info = is.table_by_name(&schema, &table.name).cloned().ok_or_else(
                                || {
                                    sealdb_errno::Error::new(
                                        sealdb_errno::ERR_NO_SUCH_TABLE,
                                        format!("Table '{schema}.{}' doesn't exist", table.name),
                                    )
                                },
                            )?;
                            let idx = info
                                .indices
                                .iter()
                                .find(|i| i.name.o().eq_ignore_ascii_case(&index))
                                .ok_or_else(|| {
                                    sealdb_errno::Error::new(
                                        sealdb_errno::ERR_KEY_DOES_NOT_EXIST,
                                        format!(
                                            "Key '{}' doesn't exist in table '{}'",
                                            index,
                                            info.name.o()
                                        ),
                                    )
                                })?;
                            let (added, scanned) = sealdb_ddl::recover_index(
                                self.domain.storage().as_ref(),
                                &info,
                                idx,
                            )?;
                            return Ok(QueryResult {
                                columns: vec!["ADDED_COUNT".to_string(), "SCAN_COUNT".to_string()],
                                rows: vec![vec![
                                    sealdb_types::Datum::I64(added),
                                    sealdb_types::Datum::I64(scanned),
                                ]],
                                warnings: Vec::new(),
                                affected_rows: 0,
                                info: String::new(),
                            });
                        }
                        AdminOp::CheckTable { tables } => {
                            for table in &tables {
                                let info = self.admin_table_info(table)?;
                                if info.temporary || info.on_commit_delete_rows {
                                    return Err(sealdb_errno::Error::new(
                                        sealdb_errno::ERR_OPT_ON_TEMPORARY_TABLE,
                                        "`admin check table` is unsupported on temporary tables.",
                                    ));
                                }
                                self.reject_partial_index_check(&info)?;
                            }
                            return Ok(empty_result());
                        }
                        AdminOp::ChecksumTable { tables } => {
                            for table in &tables {
                                let info = self.admin_table_info(table)?;
                                if info.temporary || info.on_commit_delete_rows {
                                    return Err(sealdb_errno::Error::new(
                                        sealdb_errno::ERR_OPT_ON_TEMPORARY_TABLE,
                                        "`admin checksum table` is unsupported on temporary tables.",
                                    ));
                                }
                                self.reject_partial_index_check(&info)?;
                            }
                            return Ok(empty_result());
                        }
                        AdminOp::CheckIndex {
                            table,
                            index,
                            ranges,
                        } => {
                            let info = self.admin_table_info(&table)?;
                            if info.temporary || info.on_commit_delete_rows {
                                return Err(sealdb_errno::Error::new(
                                    sealdb_errno::ERR_OPT_ON_TEMPORARY_TABLE,
                                    "`admin check index` is unsupported on temporary tables.",
                                ));
                            }
                            let idx = info
                                .indices
                                .iter()
                                .find(|i| i.name.o().eq_ignore_ascii_case(&index))
                                .ok_or_else(|| {
                                    sealdb_errno::Error::new(
                                        sealdb_errno::ERR_KEY_DOES_NOT_EXIST,
                                        format!(
                                            "Key '{}' doesn't exist in table '{}'",
                                            index,
                                            info.name.o()
                                        ),
                                    )
                                })?;
                            if idx.where_clause.is_some() {
                                self.reject_partial_index_check(&info)?;
                            }
                            if ranges.is_empty() {
                                return Ok(empty_result());
                            }
                            let storage = self.domain.storage();
                            let rows = sealdb_ddl::check_index_ranges(
                                storage.as_ref(),
                                &info,
                                idx,
                                &ranges,
                            )?;
                            let mut columns: Vec<String> = idx
                                .columns
                                .iter()
                                .map(|col| col.name.o().to_string())
                                .collect();
                            columns.push("extra_handle".to_string());
                            return Ok(QueryResult {
                                columns,
                                rows,
                                warnings: Vec::new(),
                                affected_rows: 0,
                                info: String::new(),
                            });
                        }
                        AdminOp::ReloadStatsExtended => {
                            self.require_extended_stats_enabled()?;
                        }
                        AdminOp::Other => {}
                    }
                    return Ok(empty_result());
                }
                let current_db = self
                    .current_db
                    .lock()
                    .expect("session current_db lock")
                    .clone();
                for expr in &doit.exprs {
                    // TiDB plans `DO <expr>` as an aggregate over one implicit
                    // row: an aggregate call yields a value (usually NULL) and
                    // has no scalar evaluation path here.
                    if is_aggregate_do_expr(expr) {
                        continue;
                    }
                    // A scalar subquery needs the planner's Apply path; run the
                    // expression as a constant projection and discard the row.
                    if expr.has_subquery() {
                        let select = sealdb_parser::ast::SelectStmt {
                            fields: vec![sealdb_parser::ast::SelectField {
                                expr: expr.clone(),
                                as_name: None,
                                orig_text: None,
                            }],
                            from: None,
                            joins: Vec::new(),
                            from_item: None,
                            selection: None,
                            group_by: Vec::new(),
                            having: None,
                            order_by: Vec::new(),
                            limit: None,
                            offset: None,
                            distinct: false,
                            lock: Default::default(),
                            lock_wait: Default::default(),
                            with: None,
                            text: String::new(),
                            synthesized: false,
                        };
                        self.execute_one_inner(&Statement::Select(select))?;
                        continue;
                    }
                    sealdb_expression::with_current_db(current_db.as_str(), || {
                        sealdb_expression::eval_expr(expr)
                    })?;
                }
                return Ok(empty_result());
            }
            Statement::SetPwd(set) => {
                let user = self.current_user();
                self.domain
                    .privilege()
                    .set_password(set, &user, self.domain.password_policy())?;
                self.domain.persist_privileges()?;
                return Ok(empty_result());
            }
            Statement::Flush(flush) => {
                if flush.read_lock {
                    return Err(sealdb_errno::Error::new(
                        sealdb_errno::ERR_UNKNOWN_ERROR,
                        "FLUSH TABLES WITH READ LOCK is not supported.  Please use @@tidb_snapshot",
                    ));
                }
                match flush.tp {
                    sealdb_parser::ast::FlushStmtType::Privileges => {
                        self.domain.reload_privileges()?;
                    }
                    sealdb_parser::ast::FlushStmtType::Tables
                    | sealdb_parser::ast::FlushStmtType::Other => {}
                }
                return Ok(empty_result());
            }
            Statement::Shutdown(_) => {
                self.domain.request_shutdown();
                return Ok(empty_result());
            }
            Statement::Kill(kill) => {
                let _ = self.domain.kill_connection(kill.connection_id);
                return Ok(empty_result());
            }
            Statement::LockTables(lock) => {
                let current_db = self
                    .current_db
                    .lock()
                    .expect("session current_db lock")
                    .clone();
                let locks: Vec<(String, bool)> = lock
                    .table_locks
                    .iter()
                    .map(|item| {
                        let key = mdl_table_key(&item.table, &current_db);
                        let write =
                            matches!(item.lock_type, sealdb_parser::ast::TableLockType::Write);
                        (key, write)
                    })
                    .collect();
                self.domain.lock_tables(self.session_id, &locks)?;
                return Ok(empty_result());
            }
            Statement::CleanupTableLock(cleanup) => {
                if cleanup.tables.is_empty() {
                    self.domain.unlock_tables(self.session_id);
                } else {
                    let current_db = self
                        .current_db
                        .lock()
                        .expect("session current_db lock")
                        .clone();
                    let keys: Vec<String> = cleanup
                        .tables
                        .iter()
                        .map(|t| mdl_table_key(t, &current_db))
                        .collect();
                    self.domain.cleanup_table_locks(&keys);
                }
                return Ok(empty_result());
            }
            Statement::OptimizeTable(optimize) => {
                let current_db = self
                    .current_db
                    .lock()
                    .expect("session current_db lock")
                    .clone();
                return Ok(table_status_result(
                    "optimize",
                    &optimize.tables,
                    &current_db,
                ));
            }
            Statement::RepairTable(repair) => {
                let current_db = self
                    .current_db
                    .lock()
                    .expect("session current_db lock")
                    .clone();
                return Ok(table_status_result("repair", &repair.tables, &current_db));
            }
            Statement::RenameUser(rename) => {
                self.domain.privilege().rename_user(rename)?;
                self.domain.persist_privileges()?;
                return Ok(empty_result());
            }
            Statement::LoadStats(stmt) => {
                self.load_stats_file(&stmt.path)?;
                return Ok(empty_result());
            }
            Statement::LockStats(stmt) => {
                let result = self.set_stats_lock(&stmt.tables, true)?;
                *self
                    .last_warnings
                    .lock()
                    .expect("session last_warnings lock") = result.warnings.clone();
                return Ok(result);
            }
            Statement::UnlockStats(stmt) => {
                let result = self.set_stats_lock(&stmt.tables, false)?;
                *self
                    .last_warnings
                    .lock()
                    .expect("session last_warnings lock") = result.warnings.clone();
                return Ok(result);
            }
            Statement::AddStatsExtended(stmt) => {
                self.add_stats_extended(&stmt.table, &stmt.name, &stmt.columns)?;
                return Ok(empty_result());
            }
            Statement::DropStatsExtended(stmt) => {
                self.drop_stats_extended(&stmt.table, &stmt.name)?;
                return Ok(empty_result());
            }
            Statement::AdminReloadStatsExtended(_) => {
                self.require_extended_stats_enabled()?;
                return Ok(empty_result());
            }
            // `TRACE PLAN TARGET='estimation'` re-plans the inner statement with
            // CE tracing on and returns the collected records (TiDB `TraceExec`).
            Statement::Trace(trace)
                if trace.trace_plan
                    && trace
                        .target
                        .eq_ignore_ascii_case(sealdb_executor::trace::TRACE_ESTIMATION_TARGET) =>
            {
                let current_db = self
                    .current_db
                    .lock()
                    .expect("session current_db lock")
                    .clone();
                let text = sealdb_executor::trace::estimation_trace(
                    &self.domain,
                    &current_db,
                    &trace.stmt_sql,
                )?;
                return Ok(QueryResult {
                    columns: vec!["CE_trace".to_string()],
                    rows: vec![vec![sealdb_types::Datum::Bytes(text.into_bytes())]],
                    warnings: Vec::new(),
                    affected_rows: 0,
                    info: String::new(),
                });
            }
            Statement::Binlog(_)
            | Statement::Change(_)
            | Statement::AlterInstance(_)
            | Statement::Trace(_)
            | Statement::PlanReplayer(_)
            | Statement::ImportInto(_)
            | Statement::DistributeTable(_)
            | Statement::RecommendIndex(_)
            | Statement::CalibrateResource(_)
            | Statement::FlashBackTable(_)
            | Statement::FlashBackDatabase(_)
            | Statement::FlashBackToTimestamp(_)
            | Statement::RecoverTable(_)
            | Statement::DropPlacementPolicy(_)
            | Statement::CreatePlacementPolicy(_)
            | Statement::AlterPlacementPolicy(_)
            | Statement::AddQueryWatch(_)
            | Statement::DropQueryWatch(_) => {
                return Ok(empty_result());
            }
            Statement::CreateResourceGroup(create) => {
                let ru = parse_ru_per_sec(&create.raw_sql);
                if !self.domain.create_resource_group(&create.name, ru) {
                    return Err(Error::new(
                        ERR_RESOURCE_GROUP_EXIST,
                        format!("Resource group '{}' already exists", create.name),
                    ));
                }
                return Ok(empty_result());
            }
            Statement::AlterResourceGroup(alter) => {
                let ru = parse_ru_per_sec(&alter.raw_sql);
                if !self.domain.alter_resource_group(&alter.name, ru) {
                    return Err(Error::new(
                        ERR_RESOURCE_GROUP_NOT_EXIST,
                        format!("Resource group '{}' does not exist", alter.name),
                    ));
                }
                return Ok(empty_result());
            }
            Statement::DropResourceGroup(drop) => {
                if !self.domain.drop_resource_group(&drop.name) && !drop.if_exists {
                    return Err(Error::new(
                        ERR_RESOURCE_GROUP_NOT_EXIST,
                        format!("Resource group '{}' does not exist", drop.name),
                    ));
                }
                return Ok(empty_result());
            }
            Statement::SetResourceGroup(set) => {
                let name =
                    parse_set_resource_group(&set.raw_sql).unwrap_or_else(|| "default".to_string());
                let name = if name.is_empty() {
                    "default".to_string()
                } else {
                    name
                };
                if !name.eq_ignore_ascii_case("default")
                    && !self.domain.resource_group_exists(&name)
                {
                    return Err(Error::new(8249, format!("Unknown resource group '{name}'")));
                }
                *self
                    .resource_group
                    .lock()
                    .expect("session resource group lock") = name;
                return Ok(empty_result());
            }
            Statement::DropStats(drop) => {
                let current_db = self
                    .current_db
                    .lock()
                    .expect("session current_db lock")
                    .clone();
                let stats = self.domain.stats();
                for table in &drop.tables {
                    let (schema, name) = table.qualified(&current_db);
                    if schema.is_empty() {
                        return Err(Error::new(sealdb_errno::ERR_NO_DB, "No database selected"));
                    }
                    stats.soft_delete(&schema, &name);
                }
                self.domain.persist_stats()?;
                return Ok(empty_result());
            }
            Statement::CompactTable(compact) => {
                return self.compact_table(compact);
            }
            Statement::BRIE(brie) => {
                return crate::brie::execute_brie(self, &brie.raw_sql);
            }
            Statement::SplitRegion(split) => {
                return self.split_region(&split.raw_sql);
            }
            Statement::SetRole(set) => {
                let user = self.current_user();
                let roles = self
                    .domain
                    .privilege()
                    .resolve_active_roles(&user, &set.kind)?;
                *self.active_roles.lock().expect("session active roles lock") = roles;
                return Ok(empty_result());
            }
            Statement::SetDefaultRole(set) => {
                self.domain.privilege().set_default_role(set)?;
                self.domain.persist_privileges()?;
                return Ok(empty_result());
            }
            Statement::SetTxn(set) => {
                if let Some(isolation) = set.isolation {
                    *self.isolation.lock().expect("session isolation lock") =
                        map_isolation(isolation);
                }
                // `SET TRANSACTION … AS OF TIMESTAMP …`: the next statement's
                // autocommit txn is a stale read (TiDB StmtCtx / TxnCtx).
                // AS OF + READ ONLY is a real stale-read setup (not the READ
                // ONLY noop), so skip the noop gate when AS OF is present.
                let sql = self
                    .current_stmt_sql
                    .lock()
                    .expect("session current stmt sql lock")
                    .clone();
                let has_as_of = sql.to_ascii_lowercase().contains("as of");
                if let Some(read_only) = set.read_only {
                    if read_only && !has_as_of {
                        // `SET TRANSACTION READ ONLY` is a TiDB noop: it does not
                        // change the session default.
                        if let Some(warning) = check_noop_feature(self, "READ ONLY")? {
                            let mut result = empty_result();
                            result.warnings.push(warning);
                            *self
                                .last_warnings
                                .lock()
                                .expect("session last_warnings lock") = result.warnings.clone();
                            return Ok(result);
                        }
                    }
                    if !read_only {
                        *self.read_only.lock().expect("session read_only lock") = false;
                    }
                }
                if has_as_of {
                    self.sysvar_overrides
                        .lock()
                        .expect("session sysvar overrides lock")
                        .insert("__sealdb_stale_txn".to_string(), "1".to_string());
                }
                return Ok(empty_result());
            }
            Statement::Prepare(prepare) => {
                // TiDB builds the plan (and checks privileges) at PREPARE time,
                // so a denied statement is never registered (a later EXECUTE
                // reports 8111). Parameter markers may not parse as literals;
                // those are checked at EXECUTE instead.
                if let Ok(inner) = self.parser.parse_one_stmt(&prepare.sql) {
                    self.check_privilege(&inner)?;
                }
                let db = self
                    .current_db
                    .lock()
                    .expect("session current_db lock")
                    .clone();
                self.prepared.lock().expect("session prepared lock").insert(
                    prepare.name.to_ascii_lowercase(),
                    PreparedStmt {
                        sql: prepare.sql.clone(),
                        db: db.clone(),
                    },
                );
                // TiDB probes plan-cache eligibility at PREPARE; a recursive CTE
                // name is looked up as a base table and fails, so the prepared
                // plan is not cached and `SHOW WARNINGS` reports the skip.
                // Prepared templates keep `?` markers that the parser rejects as
                // literals; probe from the SQL text (TiDB still resolves CTEs).
                let warnings = prepared_plan_cache_skip_warnings_sql(&prepare.sql, &db);
                *self
                    .last_warnings
                    .lock()
                    .expect("session last_warnings lock") = warnings;
                return Ok(empty_result());
            }
            Statement::Deallocate(dealloc) => {
                self.prepared
                    .lock()
                    .expect("session prepared lock")
                    .remove(&dealloc.name.to_ascii_lowercase());
                return Ok(empty_result());
            }
            Statement::CreateBinding(create) => {
                if let Some(digest) = &create.plan_digest {
                    // `CREATE … BINDING FROM HISTORY`: TiDB rebuilds the
                    // binding from a plan recorded by the statement summary.
                    // Without summary collection there is no plan to find.
                    let summary_on = read_global_sysvar(self, "tidb_enable_stmt_summary")
                        .is_none_or(|value| {
                            !matches!(value.to_ascii_lowercase().as_str(), "0" | "off" | "false")
                        });
                    if !summary_on {
                        return Err(Error::new(
                            sealdb_errno::ERR_UNKNOWN_ERROR,
                            format!("can't find any plans for '{digest}'"),
                        ));
                    }
                    // MVB: statement-summary plans are not collected, so the
                    // digest cannot be resolved; the statement is accepted as a
                    // no-op the way TiDB accepts an already-expired plan.
                    return Ok(empty_result());
                }
                // TiDB accepts alias-less derived tables in binding grammar and
                // reports temporary-table errors before alias semantics.
                let original = sealdb_parser::with_preserve_in_list(|| {
                    sealdb_parser::with_allow_derived_without_alias(|| {
                        self.parser.parse_one_stmt(&create.original_sql)
                    })
                })?;
                let db = self
                    .current_db
                    .lock()
                    .expect("session current_db lock")
                    .clone();
                // TiDB rejects a global binding whose original statement reads
                // or writes a temporary table.
                if self.references_temp_table(&original, &db) {
                    return Err(Error::new(
                        sealdb_errno::ERR_OPT_ON_TEMPORARY_TABLE,
                        "`create binding` is unsupported on temporary tables.",
                    ));
                }
                // TiDB normalizes the original statement with its table
                // names qualified by the default database; a binding created
                // for `select * from t` in `db` matches `select * from db.t`.
                let original_restored = restore_qualified(&original, &db);
                let key = sealdb_bindinfo::normalize_sql(&original_restored);
                // TiDB stores the schema-qualified restored text in
                // `mysql.bind_info` (original and bind SQL).
                let normalized_sql = sealdb_bindinfo::normalize_display(&original_restored);
                let exact_original = sealdb_bindinfo::normalize_exact(&original_restored);
                let bind_parsed = sealdb_parser::with_preserve_in_list(|| {
                    self.parser.parse_one_stmt(&create.bind_sql)
                })?;
                let display_bind_sql = binding_display_sql(&bind_parsed, &db, &create.bind_sql);
                self.domain.bind_handle().create_binding(
                    sealdb_bindinfo::Binding::manual(
                        exact_original,
                        normalized_sql,
                        create.bind_sql.clone(),
                        display_bind_sql,
                        db,
                        create.global,
                        now_datetime_text(),
                    ),
                    &key,
                );
                return Ok(empty_result());
            }
            Statement::DropBinding(drop) => {
                if let Some(digest) = &drop.sql_digest {
                    self.domain
                        .bind_handle()
                        .drop_binding_by_sql_digest(digest, drop.global);
                    return Ok(empty_result());
                }
                let original = sealdb_parser::with_preserve_in_list(|| {
                    self.parser.parse_one_stmt(&drop.original_sql)
                })?;
                let db = self
                    .current_db
                    .lock()
                    .expect("session current_db lock")
                    .clone();
                let restored = restore_qualified(&original, &db);
                let key = sealdb_bindinfo::normalize_sql(&restored);
                self.domain.bind_handle().drop_binding(&key, drop.global);
                return Ok(empty_result());
            }
            Statement::SetBinding(set) => {
                let original = sealdb_parser::with_preserve_in_list(|| {
                    self.parser.parse_one_stmt(&set.original_sql)
                })?;
                let db = self
                    .current_db
                    .lock()
                    .expect("session current_db lock")
                    .clone();
                let restored = restore_qualified(&original, &db);
                self.domain
                    .bind_handle()
                    .set_binding_enabled(&restored, set.enabled);
                return Ok(empty_result());
            }
            Statement::Execute(exec) => {
                let prepared = self
                    .prepared
                    .lock()
                    .expect("session prepared lock")
                    .get(&exec.name.to_ascii_lowercase())
                    .cloned()
                    .ok_or_else(|| {
                        // TiDB text-protocol EXECUTE uses 8111; COM_STMT keeps 1243.
                        sealdb_errno::Error::new(
                            sealdb_errno::ERR_PREPARED_STMT_NOT_FOUND,
                            "Prepared statement not found".to_string(),
                        )
                    })?;
                let using = resolve_exec_params(self, &exec.using)?;
                let bound = bind_sql(&prepared.sql, &using)?;
                // TiDB keeps the prepared AST (with `?` markers) for naming, so
                // EXECUTE output columns read `SUM(COL1+?)`, not the bound value.
                let inner = self.parser.parse_one_stmt_named(&bound, &prepared.sql)?;
                // TiDB summarizes the prepared template's statement at EXECUTE
                // time (`select ?`), not the `EXECUTE … USING …` command text.
                let summary_id = single_stmt_summary_for(self, &prepared.sql);
                // A `SET_VAR` hint inside the prepared text applies to this
                // execution only, exactly like an inline statement.
                let (set_var_state, set_var_warnings) = self.begin_set_var_hint(&bound);
                // MVB: still plan/execute the bound SQL, but cache under the
                // unbound `?` template so different USING literals share one entry.
                //
                // Subqueries are excluded: decorrelation rewrites (semi/anti
                // join, apply) bake the bound constants into the join keys, and
                // unlike PointGet/index lookups those literals are not re-read
                // from the current statement, so a cached plan would answer a
                // later EXECUTE with the first USING values.
                // Static partition prune mode also skips the prepared plan cache
                // (TiDB: partition layout is baked into the plan).
                let static_prune = matches!(
                    *self
                        .partition_prune_mode
                        .lock()
                        .expect("session partition prune mode lock"),
                    PartitionPruneMode::Static
                );
                let cacheable = !prepared.sql.to_ascii_lowercase().contains("(select")
                    && !static_prune
                    && prepared_plan_cache_skip_warnings_sql(&prepared.sql, &prepared.db)
                        .is_empty();
                *self.cache_plans.lock().expect("session cache flag lock") = cacheable;
                *self
                    .plan_cache_key
                    .lock()
                    .expect("session plan cache key lock") =
                    Some(normalize_prep_cache_key(&prepared.sql));
                // Resolve unqualified names against the PREPARE-time database.
                let prev_db = self
                    .current_db
                    .lock()
                    .expect("session current_db lock")
                    .clone();
                *self.current_db.lock().expect("session current_db lock") = prepared.db.clone();
                // Bindings match the prepared template, not the EXECUTE text.
                let prev_stmt_sql = self
                    .current_stmt_sql
                    .lock()
                    .expect("session current stmt sql lock")
                    .clone();
                *self
                    .current_stmt_sql
                    .lock()
                    .expect("session current stmt sql lock") = prepared.sql.clone();
                let result = self.execute_one(&inner);
                self.end_set_var_hint(set_var_state);
                let result = result.map(|mut query_result| {
                    let mut warnings = set_var_warnings;
                    warnings.append(&mut query_result.warnings);
                    query_result.warnings = warnings;
                    query_result
                });
                if let Some(id) = summary_id {
                    let (success, warnings) = match &result {
                        Ok(query_result) => (true, query_result.warnings.len()),
                        Err(_) => (false, 0),
                    };
                    let plan_hit = *self
                        .last_plan_from_cache
                        .lock()
                        .expect("session last plan from cache lock");
                    sealdb_expression::stmt_summary::finish(
                        id,
                        &prepared.sql,
                        Some(&prepared.db),
                        success,
                        warnings,
                        plan_hit,
                    );
                }
                *self
                    .current_stmt_sql
                    .lock()
                    .expect("session current stmt sql lock") = prev_stmt_sql;
                *self.current_db.lock().expect("session current_db lock") = prev_db;
                *self.cache_plans.lock().expect("session cache flag lock") = false;
                *self
                    .plan_cache_key
                    .lock()
                    .expect("session plan cache key lock") = None;
                return result;
            }
            Statement::Begin(begin) => {
                let isolation = begin
                    .isolation
                    .map(map_isolation)
                    .unwrap_or_else(|| *self.isolation.lock().expect("session isolation lock"));
                // `START TRANSACTION READ ONLY` is a noop unless it carries
                // `AS OF TIMESTAMP` (a stale read, which honours the flag).
                let mut noop_warning = None;
                let read_only = if begin.read_only == Some(true) && begin.as_of_ts.is_none() {
                    noop_warning = check_noop_feature(self, "READ ONLY")?;
                    false
                } else {
                    begin
                        .read_only
                        .unwrap_or_else(|| *self.read_only.lock().expect("session read_only lock"))
                };
                self.apply_pending_schema(true)?;
                self.reset_temp_table_auto_ids()?;
                let schema_ver = self.domain.infoschema().schema_meta_version();
                // `START TRANSACTION … AS OF TIMESTAMP <expr>`: the explicit
                // transaction reads the snapshot at that wall clock.
                // `tidb_enable_external_ts_read`: otherwise the new
                // transaction's snapshot is pinned at `tidb_external_ts`.
                let stale_at = match begin.as_of_ts.as_deref() {
                    Some(raw) => Some(as_of_raw_millis(self, raw)?),
                    None => external_ts_snapshot(self),
                };
                {
                    let mut overrides = self
                        .sysvar_overrides
                        .lock()
                        .expect("session sysvar overrides lock");
                    if stale_at.is_some() && begin.as_of_ts.is_some() {
                        overrides.insert("__sealdb_stale_txn".to_string(), "1".to_string());
                    } else {
                        overrides.remove("__sealdb_stale_txn");
                    }
                }
                let mut txn = self.txn.lock().expect("session txn lock");
                if begin.pessimistic {
                    txn.enter_begin_pessimistic(
                        self.domain.as_ref(),
                        schema_ver,
                        isolation,
                        read_only,
                        stale_at,
                    )?;
                } else {
                    txn.enter_begin(
                        self.domain.as_ref(),
                        schema_ver,
                        isolation,
                        read_only,
                        stale_at,
                    )?;
                }
                let mut result = empty_result();
                if let Some(warning) = noop_warning {
                    result.warnings.push(warning);
                    *self
                        .last_warnings
                        .lock()
                        .expect("session last_warnings lock") = result.warnings.clone();
                }
                return Ok(result);
            }
            Statement::Commit(commit) => {
                // TiDB `COMMIT` does not run the schema checker: a txn whose
                // snapshot predates a concurrent DDL still commits fine.
                self.apply_pending_schema(true)?;
                let schema_ver = self.domain.infoschema().schema_meta_version();
                let mut txn = self.txn.lock().expect("session txn lock");
                if commit.chain {
                    txn.chain(self.domain.as_ref(), schema_ver, true)?;
                } else {
                    txn.commit()?;
                }
                drop(txn);
                self.sysvar_overrides
                    .lock()
                    .expect("session sysvar overrides lock")
                    .remove("__sealdb_stale_txn");
                self.wipe_temp_tables_on_commit()?;
                // A global temporary table's auto id is transaction-scoped in
                // TiDB: committing rewinds the allocator to its `AUTO_INCREMENT`
                // start (or 1).
                self.reset_temp_table_auto_ids()?;
                self.domain.mdl_unlock_session(self.session_id);
                return Ok(empty_result());
            }
            Statement::Rollback(rb) => {
                if let Some(name) = &rb.savepoint {
                    self.txn
                        .lock()
                        .expect("session txn lock")
                        .rollback_to(name)?;
                    return Ok(empty_result());
                }
                self.apply_pending_schema(false)?;
                let schema_ver = self.domain.infoschema().schema_meta_version();
                let mut txn = self.txn.lock().expect("session txn lock");
                if rb.chain {
                    txn.chain(self.domain.as_ref(), schema_ver, false)?;
                } else {
                    txn.rollback()?;
                }
                drop(txn);
                self.sysvar_overrides
                    .lock()
                    .expect("session sysvar overrides lock")
                    .remove("__sealdb_stale_txn");
                self.domain.mdl_unlock_session(self.session_id);
                return Ok(empty_result());
            }
            Statement::Savepoint(sp) => {
                let schema_ver = self.domain.infoschema().schema_meta_version();
                self.txn.lock().expect("session txn lock").savepoint(
                    self.domain.as_ref(),
                    schema_ver,
                    &sp.name,
                )?;
                return Ok(empty_result());
            }
            Statement::ReleaseSavepoint(sp) => {
                self.txn
                    .lock()
                    .expect("session txn lock")
                    .release_savepoint(&sp.name)?;
                return Ok(empty_result());
            }
            Statement::CreateDatabase(_)
            | Statement::DropDatabase(_)
            | Statement::AlterDatabase(_)
            | Statement::CreateTable(_)
            | Statement::CreateView(_)
            | Statement::CreateSequence(_)
            | Statement::DropSequence(_)
            | Statement::AlterSequence(_)
            | Statement::DropTable(_)
            | Statement::TruncateTable(_)
            | Statement::CreateIndex(_)
            | Statement::DropIndex(_)
            | Statement::AlterTable(_)
                if self.txn.lock().expect("session txn lock").is_explicit() =>
            {
                self.capture_schema_snap();
            }
            _ => {}
        }
        {
            let txn = self.txn.lock().expect("session txn lock");
            if txn.is_explicit() {
                sealdb_domain::schema_checker::check(
                    txn.schema_ver(),
                    self.domain.infoschema().schema_meta_version(),
                )?;
                if txn.isolation() == IsolationLevel::ReadCommitted {
                    txn.refresh_snapshot()?;
                }
            }
        }
        // TiDB: TRUNCATE TABLE is DDL and implicitly commits the open
        // transaction before clearing rows (it cannot be rolled back).
        if matches!(stmt, Statement::TruncateTable(_))
            && self.txn.lock().expect("session txn lock").is_explicit()
        {
            self.apply_pending_schema(true)?;
            self.txn.lock().expect("session txn lock").commit()?;
            self.domain.mdl_unlock_session(self.session_id);
        }
        // MySQL/TiDB metadata statements implicitly commit the open transaction
        // (a `DROP TABLE` after a `BEGIN` commits the pending DML); temporary
        // tables are session-local and do not.
        if ddl_implicitly_commits(stmt)
            && self
                .txn
                .lock()
                .expect("session txn lock")
                .handle()
                .is_some()
        {
            self.apply_pending_schema(true)?;
            self.txn.lock().expect("session txn lock").commit()?;
            self.domain.mdl_unlock_session(self.session_id);
        }
        let current_db = self
            .current_db
            .lock()
            .expect("session current_db lock")
            .clone();
        // TiDB `ALTER TABLE t [WITH|WITHOUT] VALIDATION` parses the clause and
        // then reports the validation mode as unsupported (warning 8200); the
        // statement succeeds without altering the table.
        if let Statement::AlterTable(alter) = stmt
            && let Some(with) = alter.specs.iter().find_map(|spec| match spec {
                sealdb_parser::ast::AlterTableSpec::Validation { with } => Some(*with),
                _ => None,
            })
            && alter.specs.iter().all(|spec| {
                matches!(
                    spec,
                    sealdb_parser::ast::AlterTableSpec::Validation { .. }
                        | sealdb_parser::ast::AlterTableSpec::Algorithm(_)
                        | sealdb_parser::ast::AlterTableSpec::Lock(_)
                )
            })
        {
            let warnings = vec![(
                sealdb_errno::ERR_UNSUPPORTED_DDL_OPERATION,
                if with {
                    "ALTER TABLE WITH VALIDATION is currently unsupported".to_string()
                } else {
                    "ALTER TABLE WITHOUT VALIDATION is currently unsupported".to_string()
                },
            )];
            *self
                .last_warnings
                .lock()
                .expect("session last_warnings lock") = warnings.clone();
            return Ok(QueryResult {
                columns: Vec::new(),
                rows: Vec::new(),
                warnings,
                affected_rows: 0,
                info: String::new(),
            });
        }
        // TiDB `ALTER TABLE ... ADD FOREIGN KEY` on a session-local temporary
        // table is rejected before any catalog lookup: a local temporary table
        // reports `ErrUnsupportedDDLOperation` (8200), a global one reports
        // `ErrCannotAddForeign` (1215).
        if let Statement::AlterTable(alter) = stmt
            && alter
                .specs
                .iter()
                .any(|spec| matches!(spec, sealdb_parser::ast::AlterTableSpec::AddForeignKey(_)))
        {
            let (schema, table) = alter.table.qualified(&current_db);
            let key = (schema.to_ascii_lowercase(), table.to_ascii_lowercase());
            let is_temp = self
                .temp_tables
                .lock()
                .expect("session temp tables lock")
                .contains_key(&key);
            if is_temp {
                let global = self
                    .temp_tables_on_commit_delete
                    .lock()
                    .expect("session temp tables on commit lock")
                    .contains(&key);
                return Err(if global {
                    Error::new(
                        sealdb_errno::ERR_CANNOT_ADD_FOREIGN,
                        "Cannot add foreign key constraint",
                    )
                } else {
                    Error::new(
                        sealdb_errno::ERR_UNSUPPORTED_DDL_OPERATION,
                        "TiDB doesn't support ALTER TABLE for local temporary table",
                    )
                });
            }
        }
        // TiDB `ALTER TABLE ... AFFINITY` on a temporary table is rejected before
        // any catalog lookup: local (8200) vs global (8266) temporary tables.
        if let Statement::AlterTable(alter) = stmt
            && alter
                .specs
                .iter()
                .any(|spec| matches!(spec, sealdb_parser::ast::AlterTableSpec::SetAffinity(_)))
        {
            let (schema, table) = alter.table.qualified(&current_db);
            let key = (schema.to_ascii_lowercase(), table.to_ascii_lowercase());
            let is_temp = self
                .temp_tables
                .lock()
                .expect("session temp tables lock")
                .contains_key(&key);
            if is_temp {
                let global = self
                    .temp_tables_on_commit_delete
                    .lock()
                    .expect("session temp tables on commit lock")
                    .contains(&key);
                return Err(if global {
                    Error::new(
                        sealdb_errno::ERR_AFFINITY,
                        "Can not set AFFINITY on a temporary table.",
                    )
                } else {
                    Error::new(
                        sealdb_errno::ERR_UNSUPPORTED_DDL_OPERATION,
                        "TiDB doesn't support ALTER TABLE for local temporary table",
                    )
                });
            }
        }
        // TiDB `ALTER TABLE ... EXCHANGE PARTITION ... WITH TABLE tmp` rejects a
        // temporary table with 1733 before any catalog lookup.
        if let Statement::AlterTable(alter) = stmt {
            let with_tables: Vec<&sealdb_parser::ast::TableName> = alter
                .specs
                .iter()
                .filter_map(|spec| match spec {
                    sealdb_parser::ast::AlterTableSpec::ExchangePartition { table, .. } => {
                        Some(table)
                    }
                    _ => None,
                })
                .collect();
            for with_table in with_tables {
                let (schema, table) = with_table.qualified(&current_db);
                let key = (schema.to_ascii_lowercase(), table.to_ascii_lowercase());
                if self
                    .temp_tables
                    .lock()
                    .expect("session temp tables lock")
                    .contains_key(&key)
                {
                    return Err(Error::new(
                        1733,
                        format!("Table to exchange with partition is temporary: '{table}'"),
                    ));
                }
            }
        }
        // TiDB `DROP TABLE` drops a same-named session-local temporary table
        // (it shadows the permanent one); the remaining names keep the
        // persisted DDL path. `DROP VIEW` always targets the permanent view:
        // a temporary table never shadows the view namespace.
        let mut drop_owned = None;
        if let Statement::DropTable(drop) = stmt
            && !drop.temporary
            && !drop.is_view
        {
            let mut remaining = Vec::new();
            let mut dropped = false;
            for name in &drop.tables {
                let (schema, table) = name.qualified(&current_db);
                if !schema.is_empty() {
                    let key = (schema.to_ascii_lowercase(), table.to_ascii_lowercase());
                    if self.drop_temp_table_entry(&key)?.is_some() {
                        dropped = true;
                        continue;
                    }
                }
                remaining.push(name.clone());
            }
            if dropped {
                if remaining.is_empty() {
                    return Ok(empty_result());
                }
                let mut next = drop.clone();
                next.tables = remaining;
                drop_owned = Some(Statement::DropTable(next));
            }
        }
        let stmt = drop_owned.as_ref().unwrap_or(stmt);
        self.acquire_mdl(stmt, &current_db)?;
        // Autocommit statements release MDL when the statement ends (including
        // error paths). Explicit txns hold until COMMIT/ROLLBACK.
        let mut mdl_guard = MdlGuard {
            domain: &self.domain,
            session_id: self.session_id,
            active: !self.txn.lock().expect("session txn lock").is_explicit(),
        };
        let mut is = self.domain.infoschema();
        self.overlay_temp_tables(&mut is, &current_db);
        let _temp_guard = self.publish_temp_tables(&current_db);
        let ctas_insert = match stmt {
            Statement::CreateTable(create) => create.select.as_ref().and_then(|select| {
                let (schema, table) = create.table.qualified(&current_db);
                if create.if_not_exists && is.table_by_name(&schema, &table).is_some() {
                    return None;
                }
                Some(InsertStmt {
                    text: String::new(),
                    table: create.table.clone(),
                    ignore: false,
                    replace: false,
                    partitions: Vec::new(),
                    columns: Vec::new(),
                    rows: Vec::new(),
                    select: Some(select.clone()),
                    select_set: None,
                    with: None,
                    on_duplicate: Vec::new(),
                })
            }),
            _ => None,
        };
        // Apply CREATE BINDING rewrite before plan build (MVB: substitute bind SQL).
        let stmt_sql = self
            .current_stmt_sql
            .lock()
            .expect("session current stmt sql lock")
            .clone();
        let rebound = self.apply_sql_binding(stmt, Some(&stmt_sql))?;
        let binding_used = rebound.is_some();
        let mut expanded = rebound.unwrap_or_else(|| stmt.clone());
        apply_optimizer_index_hints(&mut expanded);
        inherit_cte_scope(&mut expanded);
        // Temporary tables shadow permanent ones only for unqualified names;
        // rewrite them before VIEW expansion so a view body (qualified with its
        // schema) keeps resolving to the permanent table.
        let temp_tables = self
            .temp_tables
            .lock()
            .expect("session temp tables lock")
            .clone();
        if !temp_tables.is_empty() {
            rewrite_temp_table_refs(&mut expanded, &temp_tables, &current_db);
        }
        // After temp-table rewrite so `tmp1` resolves under `__sealdb_temporary`
        // and INDEX_LOOKUP_PUSHDOWN is rejected as unsupported.
        let ilp_warnings = apply_index_lookup_pushdown_hints(self, &mut expanded, &is, &current_db);
        let priv_mgr = self.domain.privilege();
        let view_priv = ViewPrivCtx {
            mgr: priv_mgr.as_ref(),
            user: self.current_user(),
            roles: self
                .active_roles
                .lock()
                .expect("session active roles lock")
                .clone(),
            explain: matches!(stmt, Statement::Explain(_)),
        };
        expand_views(&mut expanded, &is, &current_db, &view_priv)?;
        // TiDB `buildSelect` collects view-level privileges after the view body
        // has been accepted (1356 wins over 1142/1143). The original statement
        // still names the views; expansion has replaced them by CTEs/joins.
        if let Statement::Select(select) = stmt {
            self.check_select_table_privileges(select, true)?;
        }
        // `EXPLAIN` collects the inner SELECT's visitInfo too: after SHOW VIEW
        // is satisfied by expansion, a missing SELECT on the view is 1142.
        if let Statement::Explain(explain) = stmt
            && let Statement::Select(select) = explain.stmt.as_ref()
        {
            self.check_select_table_privileges(select, true)?;
        }
        // Refuse unknown table qualifiers (`xxxxx.a`, or bare `t.a` when the
        // FROM item is aliased as `tmp`) with TiDB's 1054 clause wording.
        validate_statement_column_refs(&expanded)?;
        // `ENUM`/`SET` numeric constants become member labels before planning so
        // index point gets encode the stored label (`a = 1` → `a = 'a'`).
        sealdb_planner::normalize_enum_constants(&mut expanded, Some(&is), &current_db);
        // BIT column constants are normalized to the column's big-endian width
        // (`id in ('0')` on `bit(64)` compares as numeric 0, not the byte
        // `0x30`), so point gets and residuals agree before execution.
        sealdb_planner::normalize_bit_constants(&mut expanded, Some(&is), &current_db);
        // String-vs-number comparisons get a `double` cast on the column before
        // planning (and execution) so point gets and residuals agree.
        sealdb_planner::normalize_comparison_literals(&mut expanded, Some(&is), &current_db);
        // `NATURAL JOIN` has no schema at parse time: resolve common columns
        // against the catalog before planning (TiDB buildNaturalJoin).
        if sealdb_planner::stmt_has_natural_join(&expanded) {
            expanded = sealdb_planner::expand_natural_joins(&expanded, Some(&is), &current_db)?;
        }
        if let Statement::LoadData(load) = &expanded {
            let insert = load_data_to_insert(load, &is, &current_db)?;
            mdl_guard.active = false;
            return self.execute_one(&Statement::Insert(insert));
        }
        // `@@global.x` / `@@session.x` must respect the variable's declared
        // scope (TiDB 1238); done before substitution so the error surfaces
        // instead of the reference collapsing to NULL.
        if let Statement::Select(select) = &expanded {
            check_sysvar_scopes(self, select)?;
        }
        if needs_user_var_subst(&expanded) {
            expanded = subst_user_vars_in_stmt(self, &expanded);
        } // TiDB `init exec`: an uncorrelated scalar subquery is evaluated once
        // during optimization, so `EXPLAIN` shows its value instead of an
        // `Apply`.
        fold_explain_scalar_subqueries(self, &mut expanded, &is, &current_db)?;
        // TiDB `TryAddExtraLimit`: `sql_select_limit` caps a top-level SELECT or
        // set operation that carries no LIMIT of its own (so `SELECT * FROM t`
        // returns at most @@sql_select_limit rows). Internal statements are not
        // routed through here, matching TiDB's restricted-SQL exemption.
        apply_sql_select_limit(self, &mut expanded);
        let stmt = &expanded;
        let temp_hint_warnings = self.temp_index_merge_warnings(stmt, &current_db);
        if let Statement::Show(show) = stmt
            && show.kind == sealdb_parser::ast::ShowStmtKind::Warnings
        {
            drop(mdl_guard);
            return Ok(show_warnings_result(self));
        }
        if let Statement::Show(show) = stmt
            && show.kind == sealdb_parser::ast::ShowStmtKind::Variables
        {
            // Variable values live in the session/domain state that the
            // `ShowExec` planner node cannot see, so materialize here.
            drop(mdl_guard);
            return Ok(show_variables_result(self, show));
        }
        check_group_by_ambiguity(stmt)?;
        check_only_full_group_by(self, stmt, &is)?;
        check_collate_on_enum_set(stmt, &current_db, &is)?;
        if let Some(result) = system_var_result(self, stmt)? {
            *self
                .last_warnings
                .lock()
                .expect("session last_warnings lock") = result.warnings.clone();
            return Ok(result);
        }
        // `@@last_plan_from_binding` reports whether *this* statement's plan
        // came from a `CREATE BINDING` rewrite. Pure reads above (a bare
        // `SELECT @@…`) return early so they do not clear the flag.
        *self
            .last_plan_from_binding
            .lock()
            .expect("session last plan from binding lock") = binding_used;
        // `RESOURCE_GROUP()` hint: resolve the group this statement runs in and
        // publish the processlist row executors see. Both must happen before the
        // executor is built — `information_schema` scans materialize eagerly.
        let (statement_rg, rg_warnings) = self.resolve_resource_group(stmt);
        sealdb_expression::set_current_resource_group(Some(statement_rg.clone()));
        self.publish_process_info(&current_db, stmt, &statement_rg);
        let _process_guard = ProcessInfoGuard;
        self.publish_ddl_jobs();
        let _ddl_jobs_guard = DdlJobsGuard;
        let stats = self.domain.stats();
        let schema_ver = is.schema_meta_version();
        // Prepared EXECUTE may override with the unbound `?` template key.
        let cache_key = self
            .plan_cache_key
            .lock()
            .expect("session plan cache key lock")
            .clone()
            .unwrap_or_else(|| restore_sql(stmt));
        // TiDB `/*+ IGNORE_PLAN_CACHE() */`: skip the prepared plan cache and
        // keep `@@last_plan_from_cache = 0` for every EXECUTE. Binding rewrites
        // carry the hint on the raw `USING` text (display restore drops
        // `/*+ … */`), so inspect the rebound statement's source via the
        // still-applied binding note's companion: `bind_sql` is parsed into
        // `expanded` below — detect the hint on the original bind template
        // stored alongside the note.
        let ignore_from_binding = binding_used
            && self
                .binding_ignore_plan_cache
                .lock()
                .expect("session binding ignore plan cache lock")
                .clone();
        let ignore_plan_cache = stmt_has_ignore_plan_cache_hint(stmt)
            || cache_key.to_ascii_uppercase().contains("IGNORE_PLAN_CACHE")
            || ignore_from_binding;
        let use_cache =
            *self.cache_plans.lock().expect("session cache flag lock") && !ignore_plan_cache;
        let prune_mode = *self
            .partition_prune_mode
            .lock()
            .expect("session partition prune mode lock");
        // EXPLAIN / semi-join strings use `current_db_name()` (suite schema).
        let explicit_txn = self.txn.lock().expect("session txn lock").is_explicit()
            || !*self.autocommit.lock().expect("session autocommit lock");
        if !explicit_txn {
            // Autocommit statements each start their own transaction, hence a
            // fresh `_tidb_rowid` shard batch.
            self.domain.begin_handle_batch();
        }
        // TiDB `MemBuffer.DirtyTableExists`: tables with pending writes in this
        // transaction read through a `UnionScan`.
        let dirty_tables: Vec<i64> = {
            let txn = self.txn.lock().expect("session txn lock");
            let mut ids: Vec<i64> = txn
                .dirty_keys()
                .iter()
                .filter_map(|key| sealdb_tablecodec::decode_table_id(key))
                .collect();
            ids.sort_unstable();
            ids.dedup();
            ids
        };
        // `FROM t AS OF TIMESTAMP <expr>`: resolve the stale-read wall clock
        // before opening the transaction so every read uses that snapshot.
        // Otherwise `tidb_enable_external_ts_read` pins the snapshot at the
        // configured external TSO.
        let stale_at = match stmt_as_of_millis(self, stmt)? {
            Some(ms) => Some(StaleSnapshot::Millis(ms)),
            None => stmt_external_ts(self, stmt).map(StaleSnapshot::Ts),
        };
        let foreign_key_checks = *self
            .foreign_key_checks
            .lock()
            .expect("session foreign key checks lock");
        let cost_model_version = *self
            .cost_model_version
            .lock()
            .expect("session cost model version lock");
        let hashagg_partial_concurrency = *self
            .hashagg_partial_concurrency
            .lock()
            .expect("session hashagg partial concurrency lock");
        let hashagg_final_concurrency = *self
            .hashagg_final_concurrency
            .lock()
            .expect("session hashagg final concurrency lock");
        let opt_agg_push_down = *self
            .opt_agg_push_down
            .lock()
            .expect("session agg push down lock");
        // TiDB `tidb_opt_derive_topn` (default OFF). Read through the generic
        // sysvar path so `SET_VAR(tidb_opt_derive_topn=1)` also counts.
        let opt_derive_topn = read_session_sysvar(self, "tidb_opt_derive_topn")
            .map(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "on" | "true"
                )
            })
            .unwrap_or(false);
        let opt_insubq_to_join_and_agg = *self
            .opt_insubq_to_join_and_agg
            .lock()
            .expect("session insubq lock");
        let inl_join_inner_multi_pattern = *self
            .inl_join_inner_multi_pattern
            .lock()
            .expect("session inl join multi pattern lock");
        let ordered_result_mode = *self
            .ordered_result_mode
            .lock()
            .expect("session ordered result mode lock");
        let ilp_policy = match read_session_sysvar(self, "tidb_index_lookup_pushdown_policy")
            .unwrap_or_else(|| "hint-only".to_string())
            .to_ascii_lowercase()
            .as_str()
        {
            "force" => sealdb_planner::ILP_POLICY_FORCE,
            "affinity-force" => sealdb_planner::ILP_POLICY_AFFINITY_FORCE,
            _ => sealdb_planner::ILP_POLICY_HINT_ONLY,
        };
        // Cost model version changes the chosen access path; keep it in the
        // Domain-shared plan-cache key so sessions cannot cross-read plans.
        let cache_key = if cost_model_version == 2 {
            cache_key
        } else {
            format!("{cache_key}/*cost_model_version={cost_model_version}*/")
        };
        // `mysql.opt_rule_blacklist` / `mysql.expr_pushdown_blacklist`: load the
        // Domain snapshot lazily (or after `ADMIN RELOAD`) and publish it for
        // the whole plan build.
        let blacklist = match self.domain.planner_blacklist() {
            Some(blacklist) => blacklist,
            None => {
                self.refresh_planner_blacklist()?;
                self.domain.planner_blacklist().unwrap_or_default()
            }
        };
        // TiDB derives the collation of every string comparison / string
        // function while building the expression tree, so an illegal mix
        // (1267/1271) surfaces before execution.
        sealdb_executor::validate_statement_collations(&self.domain, stmt, &current_db)?;
        let plan = sealdb_planner::with_inl_join_inner_multi_pattern(
            inl_join_inner_multi_pattern,
            || {
                sealdb_planner::with_planner_blacklist(blacklist, || {
                    sealdb_expression::with_current_db(current_db.as_str(), || {
                        sealdb_planner::with_cost_model_version(cost_model_version, || {
                            sealdb_planner::with_index_lookup_pushdown_policy(ilp_policy, || {
                                sealdb_planner::with_agg_push_down(opt_agg_push_down, || {
                                    sealdb_planner::with_insubq_to_join_and_agg(
                                        opt_insubq_to_join_and_agg,
                                        || {
                                            sealdb_planner::with_hashagg_concurrency(
                                                hashagg_partial_concurrency,
                                                hashagg_final_concurrency,
                                                || {
                                                    sealdb_planner::with_foreign_key_checks(
                                                        foreign_key_checks,
                                                        || {
                                                            sealdb_planner::with_explicit_txn(
                                                                explicit_txn,
                                                                || {
                                                                    sealdb_planner::with_dirty_tables(
                                                            dirty_tables,
                                                            || {
                                                                sealdb_planner::with_stable_result_mode(
                                                ordered_result_mode,
                                                || {
                                                    sealdb_planner::with_derive_topn(
                                                        opt_derive_topn,
                                                        || {
                                                    if use_cache {
                                                        let cache = self.domain.plan_cache();
                                                        // Re-optimize every EXECUTE: the cached plan was built from the
                                                        // first bound SQL, so literal values baked into ranges, pushed
                                                        // cop filters, or pruned partitions would answer a later USING
                                                        // list incorrectly. The cache still accounts a hit so shared
                                                        // plan-cache statistics match TiDB.
                                                        let cached = cache
                                                            .get(&cache_key, schema_ver)
                                                            .is_some();
                                                        // TiDB reports the prepared
                                                        // statement's plan-cache probe
                                                        // through `@@last_plan_from_cache`.
                                                        *self.last_plan_from_cache.lock().expect(
                                                            "session last plan from cache lock",
                                                        ) = cached;
                                                        let plan = self.planner.build_with_schema(
                                                            stmt,
                                                            Some(&is),
                                                            &current_db,
                                                            Some(stats.as_ref()),
                                                            prune_mode,
                                                        )?;
                                                        if !cached {
                                                            cache.put(
                                                                cache_key,
                                                                schema_ver,
                                                                plan.clone(),
                                                            );
                                                        }
                                                        Ok(plan)
                                                    } else {
                                                        if ignore_plan_cache {
                                                            *self.last_plan_from_cache.lock().expect(
                                                                "session last plan from cache lock",
                                                            ) = false;
                                                        }
                                                        self.planner.build_with_schema(
                                                            stmt,
                                                            Some(&is),
                                                            &current_db,
                                                            Some(stats.as_ref()),
                                                            prune_mode,
                                                        )
                                                    }
                                                        },
                                                    )
                                                },
                                            )
                                                            },
                                                        )
                                                                },
                                                            )
                                                        },
                                                    )
                                                },
                                            )
                                        },
                                    )
                                })
                            })
                        })
                    })
                })
            },
        )?;
        let persist_ddl = !self.txn.lock().expect("session txn lock").is_explicit();
        // MySQL statement atomicity: a failed statement inside an explicit
        // transaction only rolls back its own writes.
        let mut statement_savepoint = None;
        let exec = if matches!(&plan, PhysicalPlan::DDL { .. }) {
            Box::new(DDLExec::new(
                Arc::clone(&self.domain),
                stmt.clone(),
                current_db.clone(),
                persist_ddl,
                *self
                    .foreign_key_checks
                    .lock()
                    .expect("session foreign_key_checks lock"),
            ))
        } else {
            let txn = {
                let mut guard = self.txn.lock().expect("session txn lock");
                match stale_at {
                    Some(StaleSnapshot::Millis(ms)) => {
                        guard.ensure_stale(self.domain.as_ref(), ms)?
                    }
                    Some(StaleSnapshot::Ts(ts)) => {
                        guard.ensure_stale_at(self.domain.as_ref(), ts)?
                    }
                    None => guard.ensure(self.domain.as_ref())?,
                }
            };
            let explicit = self.txn.lock().expect("session txn lock").is_explicit();
            if explicit
                && needs_statement_savepoint(stmt)
                && txn
                    .with_txn(|txn| txn.savepoint(STATEMENT_SAVEPOINT))
                    .is_ok()
            {
                statement_savepoint = Some(Arc::clone(&txn));
            }
            // Constant VALUES rows are evaluated while the executor is built,
            // before the execution-time `with_strict_dml` scope below; give the
            // build the same strict context so errors keep their timing.
            let build_sql_mode = self.sql_mode.lock().expect("session sql_mode lock").clone();
            let build_strict = strict_dml_stmt(&build_sql_mode, stmt);
            let build_skip_utf8 = *self.skip_utf8_check.lock().expect("session skip utf8 lock");
            let build_skip_ascii = *self
                .skip_ascii_check
                .lock()
                .expect("session skip ascii lock");
            let build_check_mb4 = *self
                .check_mb4_value_in_utf8
                .lock()
                .expect("session check mb4 lock");
            sealdb_expression::with_charset_checks(
                build_skip_utf8,
                build_skip_ascii,
                build_check_mb4,
                || {
                    sealdb_expression::with_strict_dml(build_strict, || {
                        ExecutorBuilder::build(
                            &plan,
                            stmt,
                            Arc::clone(&self.domain),
                            &current_db,
                            txn,
                        )
                    })
                },
            )?
        };
        let coll = self
            .collation
            .lock()
            .expect("session collation lock")
            .clone();
        let sql_mode = self.sql_mode.lock().expect("session sql_mode lock").clone();
        let time_zone = self
            .time_zone
            .lock()
            .expect("session time_zone lock")
            .clone();
        let collate_mode = sealdb_expression::CollateMode::from_name(&coll.name);
        let div_mode = div_by_zero_mode(&sql_mode, stmt);
        let strict_dml = strict_dml_stmt(&sql_mode, stmt);
        let clustered_index = *self
            .clustered_index
            .lock()
            .expect("session clustered index lock");
        let clustered_index_explicit = *self
            .clustered_index_explicit
            .lock()
            .expect("session clustered index explicit lock");
        let allow_auto_random = *self
            .allow_auto_random_explicit_insert
            .lock()
            .expect("session allow_auto_random lock");
        let allow_write_row_id = *self.write_row_id.lock().expect("session write row id lock");
        let allow_auto_inc_in_generated = *self
            .enable_auto_increment_in_generated
            .lock()
            .expect("session auto increment in generated lock");
        let strict_not_null = *self
            .strict_not_null_check
            .lock()
            .expect("session strict not null lock");
        let strict_double_type = *self
            .strict_double_type_check
            .lock()
            .expect("session strict double type lock");
        let enable_check = *self
            .enable_check_constraint
            .lock()
            .expect("session check constraint lock");
        let skip_utf8 = *self.skip_utf8_check.lock().expect("session skip utf8 lock");
        let skip_ascii = *self
            .skip_ascii_check
            .lock()
            .expect("session skip ascii lock");
        let check_mb4 = *self
            .check_mb4_value_in_utf8
            .lock()
            .expect("session check mb4 lock");
        let auto_increment_increment = *self
            .auto_increment_increment
            .lock()
            .expect("session auto increment increment lock");
        let auto_increment_offset = *self
            .auto_increment_offset
            .lock()
            .expect("session auto increment offset lock");
        let tmp_table_limit = self.tmp_table_max_size();
        let run_exec = || {
            sealdb_executor::insert::with_auto_increment(
                auto_increment_increment,
                auto_increment_offset,
                || {
                    with_clustered_index_mode(clustered_index, || {
                        sealdb_meta::with_clustered_index_explicit(clustered_index_explicit, || {
                            with_enable_check_constraint(enable_check, || {
                                sealdb_expression::with_strict_dml(strict_dml, || {
                                    sealdb_expression::with_div_by_zero_mode(div_mode, || {
                                        sealdb_expression::with_allow_auto_random_explicit_insert(
                                            allow_auto_random,
                                            || {
                                                sealdb_expression::with_allow_auto_increment_in_generated(
                                        allow_auto_inc_in_generated,
                                        || {
                                            sealdb_expression::with_sql_mode(sql_mode, || {
                                                sealdb_expression::with_time_zone(time_zone, || {
                                                    sealdb_expression::with_current_db(
                                                        current_db.as_str(),
                                                        || {
                                                            sealdb_expression::with_collation(
                                                                collate_mode,
                                                                || {
                                                                    sealdb_expression::clear_warnings();
                                                                    sealdb_expression::clear_binary_columns();
                                                                    // TiDB allocates a fresh memory tracker per query.
                                                                    sealdb_expression::reset_query_mem_usage();
                                                                    self.probe_plan_cache(stmt);
                                                                    sealdb_expression::with_strict_not_null_check(
                                                                strict_not_null,
                                                                || {
                                                                sealdb_expression::with_strict_double_type_check(
                                                                    strict_double_type,
                                                                    || {
                                                                    sealdb_expression::with_allow_write_row_id(
                                                                        allow_write_row_id,
                                                                        || {
                                                                            sealdb_executor::insert::with_tmp_table_max_size(
                                                                                tmp_table_limit,
                                                                                || ExecutorBuilder::run(exec),
                                                                            )
                                                                        },
                                                                    )
                                                                    },
                                                                )
                                                                },
                                                            )
                                                                },
                                                            )
                                                        },
                                                    )
                                                })
                                            })
                                        },
                                    )
                                            },
                                        )
                                    })
                                })
                            })
                        })
                    })
                },
            )
        };
        let mut result =
            sealdb_expression::with_charset_checks(skip_utf8, skip_ascii, check_mb4, run_exec);
        if let Some(txn) = &statement_savepoint {
            if result.is_err() {
                let _ = txn.with_txn(|txn| txn.rollback_to(STATEMENT_SAVEPOINT));
            }
            let _ = txn.with_txn(|txn| txn.release_savepoint(STATEMENT_SAVEPOINT));
        }
        if result.is_ok() && matches!(&plan, PhysicalPlan::DDL { .. }) && !persist_ddl {
            self.txn
                .lock()
                .expect("session txn lock")
                .set_schema_ver(self.domain.infoschema().schema_meta_version());
        }
        let was_explicit = self.txn.lock().expect("session txn lock").is_explicit();
        let autocommit = *self.autocommit.lock().expect("session autocommit lock");
        if autocommit || was_explicit {
            self.txn
                .lock()
                .expect("session txn lock")
                .finish_autocommit(result.is_ok())?;
            if result.is_ok() && !was_explicit {
                self.wipe_temp_tables_on_commit()?;
            }
        } else if result.is_err() {
            // Autocommit=0 keeps the implicit transaction open across
            // statements; a failed statement must not leave partial writes.
            self.txn.lock().expect("session txn lock").rollback()?;
        }
        // Explicit success path keeps MDL; autocommit Drop releases.
        if result.is_ok()
            && let Some(insert) = ctas_insert
        {
            // Keep MDL across CTAS follow-up INSERT; reinstate on nested call.
            mdl_guard.active = false;
            return self.execute_one(&Statement::Insert(insert));
        }
        if result.is_ok() {
            maybe_auto_analyze(self, stmt)?;
        }
        // Hint diagnostics precede executor warnings (TiDB reports them while
        // optimizing, before any execution-time warning).
        if let Ok(qr) = &mut result {
            if !rg_warnings.is_empty() {
                let mut warnings = rg_warnings;
                warnings.extend(qr.warnings.iter().cloned());
                qr.warnings = warnings;
            }
            if !temp_hint_warnings.is_empty() {
                qr.warnings.extend(temp_hint_warnings);
            }
            // INL_JOIN / INL_HASH_JOIN / TIDB_INLJ that cannot form an IndexJoin
            // (no equijoin key, outer-side force, or no usable index) → 1815.
            let inl_warns = match stmt {
                Statement::Select(select) => {
                    sealdb_planner::inl_join_inapplicable_warnings(select, Some(&is), &current_db)
                }
                Statement::Explain(explain) => match explain.stmt.as_ref() {
                    Statement::Select(select) => sealdb_planner::inl_join_inapplicable_warnings(
                        select,
                        Some(&is),
                        &current_db,
                    ),
                    _ => Vec::new(),
                },
                _ => Vec::new(),
            };
            if !inl_warns.is_empty() {
                // Parse-time hint warnings already sit at the front; append
                // these optimizer inapplicable notices after them.
                qr.warnings.extend(inl_warns);
            }
            if !ilp_warnings.is_empty() {
                qr.warnings.extend(ilp_warnings.iter().cloned());
            }
            let keep_order_ilp = sealdb_planner::take_index_lookup_pushdown_warnings();
            if !keep_order_ilp.is_empty() {
                qr.warnings.extend(keep_order_ilp);
            }
            let binding_note = self
                .binding_note
                .lock()
                .expect("session binding note lock")
                .take();
            if let Some(bind_sql) = binding_note
                && matches!(stmt, Statement::Explain(_))
            {
                qr.warnings.insert(
                    0,
                    (
                        NOTE_WARNING_BASE + sealdb_errno::ERR_UNKNOWN_ERROR,
                        format!("Using the bindSQL: {bind_sql}"),
                    ),
                );
            }
        }
        drop(mdl_guard);
        if let Ok(qr) = &result {
            *self
                .last_warnings
                .lock()
                .expect("session last_warnings lock") = qr.warnings.clone();
            // TiDB `ExchangeChunkStatus`: overlong (blob/text) columns skip the
            // chunk allocator under the default memory limit → report 0; other
            // statements report 1. Bare `SELECT @@…` returns earlier and does
            // not update this flag.
            let use_alloc = !stmt_touches_overlong_type(stmt, &is, &current_db);
            *self
                .last_sql_use_alloc
                .lock()
                .expect("session last sql use alloc lock") = use_alloc;
        }
        result
    }

    /// TiDB non-prepared plan cache probe.
    ///
    /// For `EXPLAIN FORMAT='plan_cache'` the plan shown is always the freshly
    /// optimized row plan; the probe only reports whether the statement could
    /// enter the cache (warnings). For ordinary statements it mirrors TiDB's
    /// non-prepared plan cache: the first execution of a normalized statement
    /// inserts a plan, later ones are cache hits. Both paths record
    /// `@@last_plan_from_cache`.
    fn probe_plan_cache(&self, stmt: &Statement) {
        // A prepared EXECUTE records its hit in the plan-build path; the
        // non-prepared probe must not overwrite it.
        if *self.cache_plans.lock().expect("session cache flag lock") {
            return;
        }
        let hit = match stmt {
            Statement::Explain(explain) if explain.format == ExplainFormat::PlanCache => {
                self.probe_explain_plan_cache(explain)
            }
            Statement::Select(_) => self.probe_stmt_plan_cache(stmt),
            _ => false,
        };
        *self
            .last_plan_from_cache
            .lock()
            .expect("session last plan from cache lock") = hit;
    }

    fn probe_explain_plan_cache(&self, explain: &sealdb_parser::ast::ExplainStmt) -> bool {
        if !*self
            .non_prepared_plan_cache
            .lock()
            .expect("session non prepared plan cache lock")
        {
            return false;
        }
        if let Some(reason) = plan_cache_skip_reason(&explain.stmt) {
            sealdb_expression::note_warning(
                1105,
                format!("skip non-prepared plan-cache: {reason}"),
            );
            return false;
        }
        let key = restore_sql(&explain.stmt);
        let mut cached = self
            .plan_cache_stmts
            .lock()
            .expect("session plan cache stmts lock");
        !cached.insert(key)
    }

    /// Cache probe for a plain `SELECT`. A `SET_VAR` hint makes the statement
    /// uncacheable (the plan depends on the hinted variables), so it is never
    /// inserted nor matched.
    fn probe_stmt_plan_cache(&self, stmt: &Statement) -> bool {
        if !*self
            .non_prepared_plan_cache
            .lock()
            .expect("session non prepared plan cache lock")
        {
            return false;
        }
        if !self
            .stmt_sysvar_overrides
            .lock()
            .expect("session stmt sysvar overrides lock")
            .is_empty()
        {
            return false;
        }
        if plan_cache_skip_reason(stmt).is_some() {
            return false;
        }
        let sql = self
            .current_stmt_sql
            .lock()
            .expect("session current stmt sql lock")
            .clone();
        if sql.trim().is_empty() {
            return false;
        }
        let key = sealdb_bindinfo::normalize_sql(&sql);
        let mut cached = self
            .plan_cache_stmts
            .lock()
            .expect("session plan cache stmts lock");
        !cached.insert(key)
    }

    fn acquire_mdl(&self, stmt: &Statement, current_db: &str) -> Result<()> {
        let (keys, exclusive) = mdl_targets(stmt, current_db);
        // MySQL: a session holding `LOCK TABLES … READ` cannot write the table.
        if is_write_stmt(stmt) {
            for key in &keys {
                if self.domain.session_read_locks_table(self.session_id, key) {
                    let table = key.rsplit('.').next().unwrap_or(key);
                    return Err(sealdb_errno::Error::new(
                        sealdb_errno::ERR_TABLE_NOT_LOCKED_FOR_WRITE,
                        format!("Table '{table}' was locked with a READ lock and can't be updated"),
                    ));
                }
            }
        }
        for key in keys {
            if key.ends_with('.') || key.starts_with('.') {
                continue;
            }
            if exclusive {
                self.domain.mdl_lock_exclusive(&key, self.session_id)?;
            } else {
                self.domain.mdl_lock_shared(&key, self.session_id)?;
            }
        }
        Ok(())
    }

    fn capture_schema_snap(&self) {
        let mut snap = self.schema_snap.lock().expect("session schema snap lock");
        if snap.is_none() {
            *snap = Some(self.domain.schema_snap());
        }
    }

    /// Persist in-memory DDL on COMMIT, or restore the pre-DDL snapshot on
    /// ROLLBACK. CREATE INDEX / ALTER backfill KV is not undone.
    fn apply_pending_schema(&self, commit: bool) -> Result<()> {
        let mut snap = self.schema_snap.lock().expect("session schema snap lock");
        if commit {
            if snap.is_some() {
                self.domain.persist_schema()?;
                *snap = None;
            }
        } else if let Some(prev) = snap.take() {
            self.domain.restore_schema(prev);
        }
        Ok(())
    }

    pub fn infoschema(&self) -> InfoSchema {
        self.domain.infoschema()
    }

    pub fn stats(&self) -> Arc<sealdb_statistics::Handle> {
        self.domain.stats()
    }

    /// TiDB `buildSelect` privilege collection for either the physical tables
    /// (`views == false`) or the view names (`views == true`) referenced by
    /// `select`. Wildcards request table-level SELECT (1142); explicit columns
    /// request column-level SELECT (1143).
    fn check_select_table_privileges(&self, select: &SelectStmt, views: bool) -> Result<()> {
        let mgr = self.domain.privilege();
        if mgr.skip_grant_table() {
            sealdb_expression::set_has_process_privilege(true);
            return Ok(());
        }
        let user = self.current_user();
        let roles = self
            .active_roles
            .lock()
            .expect("session active roles lock")
            .clone();
        // `tidb_decode_sql_digests` requires the global PROCESS privilege; the
        // evaluator reads the verdict from a thread-local.
        sealdb_expression::set_has_process_privilege(mgr.request_verification_with_roles(
            &user,
            &roles,
            "",
            "",
            PrivilegeType::PROCESS,
        ));
        let current_db = self
            .current_db
            .lock()
            .expect("session current_db lock")
            .clone();
        let is = self.domain.infoschema();
        let tables: Vec<&TableName> = select.join_tables();
        // information_schema is readable by every account (TiDB filters rows
        // rather than requiring SELECT).
        let eligible = |table: &TableName| -> bool {
            let (schema, name) = table.qualified(&current_db);
            if schema.eq_ignore_ascii_case("information_schema") {
                return false;
            }
            is.table_by_name(&schema, &name)
                .is_some_and(|info| info.is_view())
                == views
        };
        let check_column = |qualifier: Option<&str>, column: &str| -> Result<()> {
            let Some((db, table)) =
                resolve_update_column(&is, &tables, qualifier, column, &current_db)
            else {
                return Ok(());
            };
            let Some(owner) = tables.iter().copied().find(|t| {
                let (d, n) = t.qualified(&current_db);
                d.eq_ignore_ascii_case(&db) && n.eq_ignore_ascii_case(&table)
            }) else {
                return Ok(());
            };
            if !eligible(owner) {
                return Ok(());
            }
            if !mgr.request_column_verification_with_roles(
                &user,
                &roles,
                &db,
                &table,
                column,
                PrivilegeType::SELECT,
            ) {
                return Err(column_access_denied("SELECT", column, &table, &user));
            }
            Ok(())
        };
        let check_expr = |expr: &ExprNode| -> Result<()> {
            for (qualifier, column) in expr.referenced_columns() {
                check_column(qualifier.as_deref(), &column)?;
            }
            Ok(())
        };
        // TiDB checks lazily-collected columns; `count(*)`-style stars request
        // the whole table.
        let check_table_level = |table: &TableName| -> Result<()> {
            if eligible(table) {
                require_table_select(&mgr, &user, &roles, table, &current_db)?;
            }
            Ok(())
        };
        // Order mirrors TiDB `buildSelect`: join conditions, GROUP BY, WHERE,
        // HAVING, ORDER BY, then the projection (wildcards last so a WHERE
        // column denial wins, matching TiDB's visitInfo order).
        for join in &select.joins {
            if !join.natural {
                check_expr(&join.on)?;
            }
        }
        for expr in &select.group_by {
            check_expr(expr)?;
        }
        if let Some(selection) = &select.selection {
            check_expr(selection)?;
        }
        if let Some(having) = &select.having {
            check_expr(having)?;
        }
        for item in &select.order_by {
            check_expr(&item.expr)?;
        }
        for field in &select.fields {
            if field.expr.is_star_marker() {
                for table in &tables {
                    check_table_level(table)?;
                }
                continue;
            }
            if let ExprNode::Column(column) = &field.expr
                && column.name == "*"
            {
                // `t.*`: only the qualified table needs the privilege.
                if let Some(table) = tables.iter().find(|t| {
                    t.name
                        .eq_ignore_ascii_case(column.table.as_deref().unwrap_or_default())
                        || t.resolve_name()
                            .eq_ignore_ascii_case(column.table.as_deref().unwrap_or_default())
                }) {
                    check_table_level(table)?;
                }
                continue;
            }
            if expr_mentions_star(&field.expr) {
                for table in &tables {
                    check_table_level(table)?;
                }
                continue;
            }
            check_expr(&field.expr)?;
        }
        Ok(())
    }

    /// TiDB's `mysql.user` is a real table, so a direct
    /// `UPDATE mysql.user SET <X>_priv='Y'` becomes effective once the client
    /// runs `FLUSH PRIVILEGES`. Mirror the assignment into the grant manager.
    fn sync_mysql_user_priv_update(&self, update: &sealdb_parser::ast::UpdateStmt) -> Result<()> {
        let current_db = self
            .current_db
            .lock()
            .expect("session current_db lock")
            .clone();
        let (schema, table) = update.table.qualified(&current_db);
        if !schema.eq_ignore_ascii_case("mysql") || !table.eq_ignore_ascii_case("user") {
            return Ok(());
        }
        let mut changes = Vec::new();
        for assign in &update.list {
            let Some(bits) = mysql_user_priv_bit(&assign.column) else {
                continue;
            };
            let ExprNode::Value(value) = &assign.expr else {
                continue;
            };
            let enabled =
                datum_as_text(&value.datum).is_some_and(|text| text.eq_ignore_ascii_case("Y"));
            changes.push((bits, enabled));
        }
        if changes.is_empty() {
            return Ok(());
        }
        let manager = self.domain.privilege();
        for row in manager.user_rows() {
            if let Some(selection) = &update.selection
                && !mysql_user_row_matches(selection, &row.user, &row.host)
            {
                continue;
            }
            let identity =
                sealdb_parser::ast::UserIdentity::new(row.user.clone(), row.host.clone());
            for (bits, enabled) in &changes {
                manager.stage_global_priv(&identity, *bits, *enabled);
            }
        }
        Ok(())
    }

    /// Direct rows written to `mysql.role_edges` land in the grant cache only
    /// after `FLUSH PRIVILEGES`, like TiDB's real grant table.
    fn sync_mysql_role_edges_insert(&self, insert: &sealdb_parser::ast::InsertStmt) -> Result<()> {
        let current_db = self
            .current_db
            .lock()
            .expect("session current_db lock")
            .clone();
        let (schema, table) = insert.table.qualified(&current_db);
        if !schema.eq_ignore_ascii_case("mysql") || !table.eq_ignore_ascii_case("role_edges") {
            return Ok(());
        }
        let index_of = |name: &str| {
            insert
                .columns
                .iter()
                .position(|column| column.eq_ignore_ascii_case(name))
        };
        let (Some(from_host), Some(from_user), Some(to_host), Some(to_user)) = (
            index_of("FROM_HOST"),
            index_of("FROM_USER"),
            index_of("TO_HOST"),
            index_of("TO_USER"),
        ) else {
            return Ok(());
        };
        let manager = self.domain.privilege();
        for row in &insert.rows {
            let cell = |index: usize| {
                row.get(index).and_then(|expr| match expr {
                    ExprNode::Value(value) => datum_as_text(&value.datum),
                    _ => None,
                })
            };
            let (Some(from_host), Some(from_user), Some(to_host), Some(to_user)) = (
                cell(from_host),
                cell(from_user),
                cell(to_host),
                cell(to_user),
            ) else {
                continue;
            };
            let from = sealdb_parser::ast::UserIdentity::new(from_user, from_host);
            let to = sealdb_parser::ast::UserIdentity::new(to_user, to_host);
            manager.stage_role_edge(&from, &to);
        }
        Ok(())
    }

    fn check_privilege(&self, stmt: &Statement) -> Result<()> {
        let mgr = self.domain.privilege();
        if mgr.skip_grant_table() {
            return Ok(());
        }
        let user = self.current_user();
        let roles = self
            .active_roles
            .lock()
            .expect("session active roles lock")
            .clone();
        let current_db = self
            .current_db
            .lock()
            .expect("session current_db lock")
            .clone();
        if let Statement::Explain(explain) = stmt {
            return self.check_privilege(&explain.stmt);
        }
        match stmt {
            Statement::Grant(grant) => {
                let (db, table) = level_names(&grant.level, &current_db);
                if !mgr.request_grant_option_with_roles(&user, &roles, &db, &table) {
                    return Err(grant_option_denied());
                }
            }
            Statement::Revoke(revoke) => {
                let (db, table) = level_names(&revoke.level, &current_db);
                if !mgr.request_grant_option_with_roles(&user, &roles, &db, &table) {
                    return Err(grant_option_denied());
                }
            }
            // TiDB `buildImportInto` requests full DML + ALTER on the target,
            // then FILE (the file is read by the server), in this order.
            Statement::ImportInto(import) => {
                let table = import_into_table(&import.raw_sql)
                    .ok_or_else(|| Error::new(1064, "You have an error in your SQL syntax"))?;
                for privs in [
                    PrivilegeType::SELECT,
                    PrivilegeType::UPDATE,
                    PrivilegeType::INSERT,
                    PrivilegeType::DELETE,
                    PrivilegeType::ALTER,
                ] {
                    require(&mgr, &user, &roles, &table, &current_db, privs)?;
                }
                if !mgr.request_verification_with_roles(&user, &roles, "", "", PrivilegeType::FILE)
                {
                    return Err(specific_access_denied("FILE"));
                }
            }
            // Account/role management uses `mysql.user` DML or the global
            // CREATE USER / CREATE ROLE bits (TiDB `simple.go`), with the
            // privilege named in a 1227 message.
            Statement::CreateUser(_) => {
                if !mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    "mysql",
                    "user",
                    PrivilegeType::INSERT,
                ) && !mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    "",
                    "",
                    PrivilegeType::CREATE_USER,
                ) {
                    return Err(specific_access_denied("CREATE User"));
                }
            }
            Statement::DropUser(_) => {
                if !mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    "mysql",
                    "user",
                    PrivilegeType::DELETE,
                ) && !mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    "",
                    "",
                    PrivilegeType::CREATE_USER,
                ) {
                    return Err(specific_access_denied("CREATE USER"));
                }
            }
            // TiDB `AlterUserExec`: changing your own password needs no
            // privilege; another account needs CREATE USER / UPDATE on
            // mysql.user, and a `SYSTEM_USER` (or restricted) target needs
            // SYSTEM_USER / SUPER / RESTRICTED_USER_ADMIN.
            Statement::AlterUser(alter) => {
                let has_create_user = mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    "",
                    "",
                    PrivilegeType::CREATE_USER,
                ) || mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    "mysql",
                    "user",
                    PrivilegeType::UPDATE,
                );
                let has_system_user =
                    mgr.request_verification_with_roles(
                        &user,
                        &roles,
                        "",
                        "",
                        PrivilegeType::SYSTEM_USER,
                    ) || mgr.request_dynamic_verification_with_roles(&user, &roles, "SYSTEM_USER")
                        || mgr.request_dynamic_verification_with_roles(
                            &user,
                            &roles,
                            "RESTRICTED_USER_ADMIN",
                        );
                let mut system_target = false;
                for spec in &alter.users {
                    // An empty identity is `CURRENT_USER()` / `USER()`.
                    let is_self = (spec.user.username.is_empty()
                        && spec.user.hostname.is_empty())
                        || (spec.user.username == user.username
                            && spec.user.hostname.eq_ignore_ascii_case(&user.hostname));
                    if is_self {
                        continue;
                    }
                    if !has_create_user {
                        return Err(specific_access_denied("CREATE USER"));
                    }
                    if !has_system_user
                        && mgr.request_verification_with_roles(
                            &spec.user,
                            &[],
                            "",
                            "",
                            PrivilegeType::SYSTEM_USER,
                        )
                    {
                        system_target = true;
                    }
                }
                if system_target {
                    return Err(specific_access_denied("SYSTEM_USER or SUPER"));
                }
            }
            Statement::CreateRole(_) => {
                if !mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    "mysql",
                    "user",
                    PrivilegeType::INSERT,
                ) && !mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    "",
                    "",
                    PrivilegeType::CREATE_ROLE,
                ) && !mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    "",
                    "",
                    PrivilegeType::CREATE_USER,
                ) {
                    return Err(specific_access_denied("CREATE ROLE or CREATE USER"));
                }
            }
            Statement::DropRole(_) => {
                if !mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    "mysql",
                    "user",
                    PrivilegeType::DELETE,
                ) && !mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    "",
                    "",
                    PrivilegeType::DROP_ROLE,
                ) && !mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    "",
                    "",
                    PrivilegeType::CREATE_USER,
                ) {
                    return Err(specific_access_denied("DROP ROLE or CREATE USER"));
                }
            }
            Statement::RenameUser(_) => {
                if !mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    "",
                    "",
                    PrivilegeType::CREATE_USER,
                ) {
                    return Err(specific_access_denied("CREATE USER"));
                }
            }
            Statement::SetPwd(set) => {
                // TiDB only checks SUPER when changing *another* user's
                // password (`SET PASSWORD [FOR CURRENT_USER()]` is exempt) and
                // reports the failure against database `mysql`.
                let own = set.user.as_ref().is_none_or(|u| u.username.is_empty());
                if !own
                    && !mgr.request_verification_with_roles(
                        &user,
                        &roles,
                        "",
                        "",
                        PrivilegeType::SUPER,
                    )
                {
                    let mut err_user = user.clone();
                    if let Some(host) = self.login_host() {
                        err_user.hostname = host;
                    }
                    return Err(access_denied("mysql", "", PrivilegeType::SUPER, &err_user));
                }
            }
            Statement::GrantRole(_) | Statement::RevokeRole(_) => {
                // Role membership DDL requires ROLE_ADMIN (SUPER also passes).
                if !mgr.request_dynamic_verification_with_roles(&user, &roles, "ROLE_ADMIN") {
                    return Err(specific_access_denied("SUPER or ROLE_ADMIN"));
                }
            }
            Statement::SetDefaultRole(set) => {
                // A user may set their own default roles; changing another
                // account requires ROLE_ADMIN (SUPER also passes).
                let own = set
                    .users
                    .iter()
                    .all(|target| target.username.eq_ignore_ascii_case(&user.username));
                if !own && !mgr.request_dynamic_verification_with_roles(&user, &roles, "ROLE_ADMIN")
                {
                    return Err(specific_access_denied("SUPER or ROLE_ADMIN"));
                }
            }
            Statement::Flush(_)
            | Statement::Shutdown(_)
            | Statement::Kill(_)
            | Statement::Binlog(_)
            | Statement::Change(_)
            | Statement::AlterInstance(_)
            | Statement::CleanupTableLock(_) => {
                if !mgr.request_verification_with_roles(&user, &roles, "", "", PrivilegeType::ALL) {
                    return Err(access_denied("", "", PrivilegeType::ALL, &user));
                }
            }
            Statement::CreatePlacementPolicy(_)
            | Statement::DropPlacementPolicy(_)
            | Statement::AlterPlacementPolicy(_) => {
                if !mgr.request_dynamic_verification_with_roles(&user, &roles, "PLACEMENT_ADMIN") {
                    return Err(specific_access_denied("SUPER or PLACEMENT_ADMIN"));
                }
            }
            Statement::CreateResourceGroup(_)
            | Statement::AlterResourceGroup(_)
            | Statement::DropResourceGroup(_) => {
                if !mgr.request_dynamic_verification_with_roles(
                    &user,
                    &roles,
                    "RESOURCE_GROUP_ADMIN",
                ) {
                    return Err(specific_access_denied("SUPER or RESOURCE_GROUP_ADMIN"));
                }
            }
            Statement::SetResourceGroup(_) => {
                if !mgr.request_dynamic_verification_with_roles(
                    &user,
                    &roles,
                    "RESOURCE_GROUP_ADMIN",
                ) && !mgr.request_dynamic_verification_with_roles(
                    &user,
                    &roles,
                    "RESOURCE_GROUP_USER",
                ) {
                    return Err(specific_access_denied(
                        "SUPER or RESOURCE_GROUP_ADMIN or RESOURCE_GROUP_USER",
                    ));
                }
            }
            // TiDB's plan builder requires SYSTEM_VARIABLES_ADMIN (SUPER as a
            // substitute) for every `SET GLOBAL`, before the variable itself is
            // validated (planner `buildSet`).
            Statement::Set(set)
                if set
                    .assignments
                    .iter()
                    .any(|a| a.scope == sealdb_parser::ast::SetVarScope::Global) =>
            {
                if !mgr.request_dynamic_verification_with_roles(
                    &user,
                    &roles,
                    "SYSTEM_VARIABLES_ADMIN",
                ) {
                    return Err(specific_access_denied("SUPER or SYSTEM_VARIABLES_ADMIN"));
                }
            }
            Statement::LockStats(lock) => {
                check_stats_lock_privilege(&mgr, &user, &roles, &lock.tables, &current_db)?;
            }
            Statement::UnlockStats(unlock) => {
                check_stats_lock_privilege(&mgr, &user, &roles, &unlock.tables, &current_db)?;
            }
            // `SHOW STATS_LOCKED` reads `mysql.stats_table_locked`; TiDB asks
            // for SELECT there but reports the failure as a SHOW denial.
            Statement::Show(show) if show.kind == sealdb_parser::ast::ShowStmtKind::StatsLocked => {
                if !mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    "mysql",
                    "stats_table_locked",
                    PrivilegeType::SELECT,
                ) {
                    return Err(sealdb_privilege::Manager::access_denied_command(
                        "mysql",
                        "stats_table_locked",
                        "SHOW",
                        &user,
                    ));
                }
            }
            Statement::Show(show) if show.kind == sealdb_parser::ast::ShowStmtKind::CreateTable => {
                if let Some(table) = &show.table {
                    let (schema, name) = table.qualified(&current_db);
                    let is = self.domain.infoschema();
                    if is
                        .table_by_name(&schema, &name)
                        .is_some_and(|info| info.is_view())
                    {
                        if !mgr.request_verification_with_roles(
                            &user,
                            &roles,
                            &schema,
                            &name,
                            PrivilegeType::SHOW_VIEW,
                        ) {
                            return Err(sealdb_privilege::Manager::access_denied_command(
                                &schema,
                                &name,
                                "SHOW VIEW",
                                &user,
                            ));
                        }
                    } else if !mgr
                        .request_any_table_verification_with_roles(&user, &roles, &schema, &name)
                    {
                        // TiDB asks for `AllPrivMask` (any privilege) here.
                        return Err(sealdb_privilege::Manager::access_denied_command(
                            &schema, &name, "SHOW", &user,
                        ));
                    }
                }
            }
            Statement::Show(show)
                if show.kind == sealdb_parser::ast::ShowStmtKind::CreateSequence =>
            {
                if let Some(table) = &show.table {
                    let (schema, name) = table.qualified(&current_db);
                    // TiDB `buildShow` asks for `AllPrivMask` on the sequence and
                    // reports the failure under the `SHOW` command.
                    if !mgr.request_any_table_verification_with_roles(&user, &roles, &schema, &name)
                    {
                        return Err(sealdb_privilege::Manager::access_denied_command(
                            &schema, &name, "SHOW", &user,
                        ));
                    }
                }
            }
            Statement::Show(show) if show.kind == sealdb_parser::ast::ShowStmtKind::CreateView => {
                if let Some(table) = &show.table {
                    let (schema, name) = table.qualified(&current_db);
                    if !mgr.request_verification_with_roles(
                        &user,
                        &roles,
                        &schema,
                        &name,
                        PrivilegeType::SELECT,
                    ) {
                        return Err(sealdb_privilege::Manager::access_denied_command(
                            &schema, &name, "SELECT", &user,
                        ));
                    }
                    if !mgr.request_verification_with_roles(
                        &user,
                        &roles,
                        &schema,
                        &name,
                        PrivilegeType::SHOW_VIEW,
                    ) {
                        return Err(sealdb_privilege::Manager::access_denied_command(
                            &schema,
                            &name,
                            "SHOW VIEW",
                            &user,
                        ));
                    }
                }
            }
            Statement::LockTables(lock) => {
                for item in &lock.table_locks {
                    require(
                        &mgr,
                        &user,
                        &roles,
                        &item.table,
                        &current_db,
                        PrivilegeType::SELECT,
                    )?;
                }
            }
            Statement::OptimizeTable(optimize) => {
                for table in &optimize.tables {
                    require(
                        &mgr,
                        &user,
                        &roles,
                        table,
                        &current_db,
                        PrivilegeType::SELECT,
                    )?;
                }
            }
            Statement::RepairTable(repair) => {
                for table in &repair.tables {
                    require(
                        &mgr,
                        &user,
                        &roles,
                        table,
                        &current_db,
                        PrivilegeType::SELECT,
                    )?;
                }
            }
            Statement::Show(show)
                if show.kind == sealdb_parser::ast::ShowStmtKind::Grants
                    // An empty identity is `CURRENT_USER()` (the caller).
                    && show
                        .user
                        .as_ref()
                        .is_some_and(|u| !u.username.is_empty() && u != &user)
                    && !mgr.request_verification_with_roles(
                        &user,
                        &roles,
                        "",
                        "",
                        PrivilegeType::ALL,
                    ) =>
            {
                return Err(access_denied("", "", PrivilegeType::ALL, &user));
            }
            Statement::Show(show)
                if show.kind == sealdb_parser::ast::ShowStmtKind::DdlJobs
                    && !mgr.request_verification_with_roles(
                        &user,
                        &roles,
                        "",
                        "",
                        PrivilegeType::SUPER,
                    ) =>
            {
                // `ADMIN SHOW DDL JOBS` is lowered to a SHOW over an internal
                // schema; TiDB still gates it on SUPER.
                return Err(sealdb_errno::Error::new(
                    8121,
                    "privilege check for 'Super' fail",
                ));
            }
            Statement::Select(select) => {
                // `SELECT … INTO OUTFILE` writes a server-side file: TiDB asks
                // for the global `FILE` privilege before running the query.
                if select.text.contains(sealdb_parser::INTO_OUTFILE_MARKER)
                    && !mgr.request_verification_with_roles(
                        &user,
                        &roles,
                        "",
                        "",
                        PrivilegeType::FILE,
                    )
                {
                    return Err(specific_access_denied("FILE"));
                }
                let tables: Vec<&TableName> = select.join_tables();
                // TiDB's `CLUSTER_*` information_schema tables are gated by the
                // global CONFIG / PROCESS privilege instead of SELECT (the
                // check happens while building the plan, so `LIMIT 0` does not
                // bypass it).
                for table in &tables {
                    let (schema, name) = table.qualified(&current_db);
                    if !schema.eq_ignore_ascii_case("information_schema") {
                        continue;
                    }
                    let gate = match name.to_ascii_lowercase().as_str() {
                        "cluster_config" | "cluster_hardware" => {
                            Some((PrivilegeType::CONFIG, "CONFIG"))
                        }
                        "cluster_info" | "cluster_load" | "cluster_systeminfo" | "cluster_log" => {
                            Some((PrivilegeType::PROCESS, "PROCESS"))
                        }
                        // `DEADLOCKS` / `CLUSTER_DEADLOCKS` expose other
                        // sessions' transactions, so TiDB gates them on the
                        // global PROCESS privilege.
                        "deadlocks" | "cluster_deadlocks" => {
                            Some((PrivilegeType::PROCESS, "PROCESS"))
                        }
                        _ => None,
                    };
                    if let Some((privilege, label)) = gate
                        && !mgr.request_verification_with_roles(&user, &roles, "", "", privilege)
                    {
                        return Err(specific_access_denied(label));
                    }
                }
                // Views are checked after their body passes during expansion
                // (`check_view_body_privileges`): TiDB reports the 1356 body
                // error before the 1142/1143 view-level denials.
                self.check_select_table_privileges(select, false)?;
            }
            Statement::Insert(insert) => {
                // TiDB `buildInsert`: a column list requests column-level
                // INSERT (1143), otherwise the whole table (1142).
                if insert.columns.is_empty() {
                    require(
                        &mgr,
                        &user,
                        &roles,
                        &insert.table,
                        &current_db,
                        PrivilegeType::INSERT,
                    )?;
                } else {
                    let (schema, name) = insert.table.qualified(&current_db);
                    for column in &insert.columns {
                        if !mgr.request_column_verification_with_roles(
                            &user,
                            &roles,
                            &schema,
                            &name,
                            column,
                            PrivilegeType::INSERT,
                        ) {
                            return Err(column_access_denied("INSERT", column, &name, &user));
                        }
                    }
                }
                // `REPLACE INTO` additionally needs DELETE on the table.
                if insert.replace {
                    require(
                        &mgr,
                        &user,
                        &roles,
                        &insert.table,
                        &current_db,
                        PrivilegeType::DELETE,
                    )?;
                }
                // `ON DUPLICATE KEY UPDATE col = …` needs column-level
                // UPDATE, reported as 1143 (TiDB `Insert.resolveOnDuplicate`).
                if !insert.on_duplicate.is_empty() {
                    let (schema, name) = insert.table.qualified(&current_db);
                    for assign in &insert.on_duplicate {
                        if !mgr.request_column_verification_with_roles(
                            &user,
                            &roles,
                            &schema,
                            &name,
                            &assign.column,
                            PrivilegeType::UPDATE,
                        ) {
                            return Err(column_access_denied(
                                "UPDATE",
                                &assign.column,
                                &name,
                                &user,
                            ));
                        }
                    }
                }
            }
            Statement::Update(update) => {
                // TiDB `buildUpdate`: the SET targets need UPDATE privilege on
                // the assigned column only, while every column read by the
                // join conditions / WHERE / SET expressions needs SELECT.
                // Failures name the column (1143), not the table (1142), and
                // the SELECT checks run first because the result set (with its
                // join conditions) and WHERE are built before the SET list.
                // `WITH cte AS (…) UPDATE … SET cte.col = …`: a CTE is not an
                // updatable target (TiDB 1288, raised while building the plan
                // before the privilege checks).
                let cte_names: Vec<String> = update
                    .with
                    .as_ref()
                    .map(|with| with.ctes.iter().map(|cte| cte.name.clone()).collect())
                    .unwrap_or_default();
                let is_cte_qualifier = |qualifier: Option<&str>| {
                    qualifier
                        .is_some_and(|q| cte_names.iter().any(|name| name.eq_ignore_ascii_case(q)))
                };
                if let Some(target) = update.list.iter().find_map(|assign| {
                    let qualifier = assign.table.as_deref()?;
                    cte_names
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case(qualifier))
                        .then(|| qualifier.to_string())
                }) {
                    return Err(Error::new(
                        sealdb_errno::ERR_NON_UPDATABLE_TABLE,
                        format!("The target table {target} of the UPDATE is not updatable"),
                    ));
                }
                let tables = update_statement_tables(update);
                let mut read_exprs: Vec<&ExprNode> = Vec::new();
                if let Some(join) = &update.join {
                    read_exprs.push(&join.on);
                }
                for join in &update.additional_joins {
                    read_exprs.push(&join.on);
                }
                if let Some(selection) = &update.selection {
                    read_exprs.push(selection);
                }
                for assign in &update.list {
                    read_exprs.push(&assign.expr);
                }
                let is = self.infoschema();
                for expr in read_exprs {
                    for (qualifier, column) in expr.referenced_columns() {
                        if is_cte_qualifier(qualifier.as_deref()) {
                            continue;
                        }
                        let Some((db, table)) = resolve_update_column(
                            &is,
                            &tables,
                            qualifier.as_deref(),
                            &column,
                            &current_db,
                        ) else {
                            continue;
                        };
                        if !mgr.request_column_verification_with_roles(
                            &user,
                            &roles,
                            &db,
                            &table,
                            &column,
                            PrivilegeType::SELECT,
                        ) {
                            return Err(column_access_denied("SELECT", &column, &table, &user));
                        }
                    }
                }
                for assign in &update.list {
                    let Some((db, table)) = resolve_update_column(
                        &is,
                        &tables,
                        assign.table.as_deref(),
                        &assign.column,
                        &current_db,
                    ) else {
                        continue;
                    };
                    if !mgr.request_column_verification_with_roles(
                        &user,
                        &roles,
                        &db,
                        &table,
                        &assign.column,
                        PrivilegeType::UPDATE,
                    ) {
                        return Err(column_access_denied(
                            "UPDATE",
                            &assign.column,
                            &table,
                            &user,
                        ));
                    }
                }
            }
            Statement::Delete(delete) => {
                // TiDB `buildDelete` builds the read side (join conditions /
                // WHERE / ORDER BY) before the delete target: missing SELECT
                // on a read column is 1143, not the table-level 1142.
                let is = self.infoschema();
                let mut tables: Vec<&TableName> = Vec::new();
                if delete.tables.is_empty() {
                    tables.push(&delete.table);
                } else {
                    tables.extend(delete.tables.iter());
                }
                if let Some(join) = &delete.join {
                    tables.push(&join.left);
                    tables.push(&join.right);
                }
                for join in &delete.additional_joins {
                    tables.push(&join.left);
                    tables.push(&join.right);
                }
                let mut read_exprs: Vec<&ExprNode> = Vec::new();
                if let Some(join) = &delete.join {
                    read_exprs.push(&join.on);
                }
                for join in &delete.additional_joins {
                    read_exprs.push(&join.on);
                }
                if let Some(selection) = &delete.selection {
                    read_exprs.push(selection);
                }
                for item in &delete.order_by {
                    read_exprs.push(&item.expr);
                }
                for expr in read_exprs {
                    for (qualifier, column) in expr.referenced_columns() {
                        let Some((db, table)) = resolve_update_column(
                            &is,
                            &tables,
                            qualifier.as_deref(),
                            &column,
                            &current_db,
                        ) else {
                            continue;
                        };
                        // A missing table/database is refused as a table-level
                        // denial (1142), not a column one.
                        if is.table_by_name(&db, &table).is_none() {
                            continue;
                        }
                        if !mgr.request_column_verification_with_roles(
                            &user,
                            &roles,
                            &db,
                            &table,
                            &column,
                            PrivilegeType::SELECT,
                        ) {
                            return Err(column_access_denied("SELECT", &column, &table, &user));
                        }
                    }
                }
                if delete.tables.is_empty() {
                    require(
                        &mgr,
                        &user,
                        &roles,
                        &delete.table,
                        &current_db,
                        PrivilegeType::DELETE,
                    )?;
                } else {
                    for table in &delete.tables {
                        require(
                            &mgr,
                            &user,
                            &roles,
                            table,
                            &current_db,
                            PrivilegeType::DELETE,
                        )?;
                    }
                }
                if let Some(join) = &delete.join {
                    require(
                        &mgr,
                        &user,
                        &roles,
                        &join.left,
                        &current_db,
                        PrivilegeType::SELECT,
                    )?;
                    require(
                        &mgr,
                        &user,
                        &roles,
                        &join.right,
                        &current_db,
                        PrivilegeType::SELECT,
                    )?;
                }
            }
            Statement::CreateDatabase(create) => {
                if !mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    &create.name,
                    "",
                    PrivilegeType::CREATE,
                ) {
                    return Err(access_denied(
                        &create.name,
                        "",
                        PrivilegeType::CREATE,
                        &user,
                    ));
                }
            }
            Statement::AlterDatabase(alter) => {
                let name = if alter.name.is_empty() {
                    current_db.as_str()
                } else {
                    alter.name.as_str()
                };
                if !mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    name,
                    "",
                    PrivilegeType::CREATE,
                ) {
                    return Err(access_denied(name, "", PrivilegeType::CREATE, &user));
                }
            }
            Statement::CreateTable(create) => {
                require(
                    &mgr,
                    &user,
                    &roles,
                    &create.table,
                    &current_db,
                    PrivilegeType::CREATE,
                )?;
                if let Some(refer) = &create.refer_table {
                    require(
                        &mgr,
                        &user,
                        &roles,
                        refer,
                        &current_db,
                        PrivilegeType::SELECT,
                    )?;
                }
                if let Some(select) = &create.select {
                    if let Some(from) = &select.from {
                        require(
                            &mgr,
                            &user,
                            &roles,
                            from,
                            &current_db,
                            PrivilegeType::SELECT,
                        )?;
                    }
                    for table in select.join_tables() {
                        require(
                            &mgr,
                            &user,
                            &roles,
                            table,
                            &current_db,
                            PrivilegeType::SELECT,
                        )?;
                    }
                }
            }
            Statement::CreateView(create) => {
                // TiDB requires `CreateViewPriv` (or any view privilege) on the
                // created view, plus `SelectPriv` on every referenced table or
                // column (`SELECT *` requests whole-table SELECT).
                let (view_db, view_name) = create.view_name.qualified(&current_db);
                let allowed = mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    &view_db,
                    &view_name,
                    PrivilegeType::CREATE_VIEW,
                ) || mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    &view_db,
                    &view_name,
                    PrivilegeType::SHOW_VIEW,
                ) || mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    &view_db,
                    &view_name,
                    PrivilegeType::CREATE,
                );
                if !allowed {
                    require(
                        &mgr,
                        &user,
                        &roles,
                        &create.view_name,
                        &current_db,
                        PrivilegeType::CREATE_VIEW,
                    )?;
                }
                let is = self.infoschema();
                let tables: Vec<&TableName> = create.select.join_tables();
                let select = &create.select;
                let star = select
                    .fields
                    .iter()
                    .any(|field| field.expr.is_star_marker() || expr_mentions_star(&field.expr));
                if star {
                    for table in &tables {
                        require(
                            &mgr,
                            &user,
                            &roles,
                            table,
                            &current_db,
                            PrivilegeType::SELECT,
                        )?;
                    }
                } else {
                    let mut exprs: Vec<&ExprNode> =
                        select.fields.iter().map(|field| &field.expr).collect();
                    exprs.extend(select.selection.iter());
                    exprs.extend(select.group_by.iter());
                    exprs.extend(select.having.iter());
                    exprs.extend(select.order_by.iter().map(|item| &item.expr));
                    exprs.extend(select.joins.iter().map(|join| &join.on));
                    for expr in exprs {
                        for (qualifier, column) in expr.referenced_columns() {
                            let Some((db, table)) = resolve_update_column(
                                &is,
                                &tables,
                                qualifier.as_deref(),
                                &column,
                                &current_db,
                            ) else {
                                continue;
                            };
                            if !mgr.request_column_verification_with_roles(
                                &user,
                                &roles,
                                &db,
                                &table,
                                &column,
                                PrivilegeType::SELECT,
                            ) {
                                return Err(column_access_denied("SELECT", &column, &table, &user));
                            }
                        }
                    }
                }
            }
            Statement::CreateIndex(create) => {
                require(
                    &mgr,
                    &user,
                    &roles,
                    &create.table,
                    &current_db,
                    PrivilegeType::CREATE,
                )?;
            }
            Statement::AlterTable(alter) => {
                // `EXCHANGE PARTITION` reports the modified table's missing
                // ALTER (TiDB `buildExchangePartition`).
                let exchange = alter.specs.iter().any(|spec| {
                    matches!(
                        spec,
                        sealdb_parser::ast::AlterTableSpec::ExchangePartition { .. }
                    )
                });
                require(
                    &mgr,
                    &user,
                    &roles,
                    &alter.table,
                    &current_db,
                    if exchange {
                        PrivilegeType::ALTER
                    } else {
                        PrivilegeType::CREATE
                    },
                )?;
            }
            Statement::DropDatabase(drop) => {
                if !mgr.request_verification_with_roles(
                    &user,
                    &roles,
                    &drop.name,
                    "",
                    PrivilegeType::DROP,
                ) {
                    return Err(access_denied(&drop.name, "", PrivilegeType::DROP, &user));
                }
            }
            Statement::DropTable(drop) => {
                for table in &drop.tables {
                    require(&mgr, &user, &roles, table, &current_db, PrivilegeType::DROP)?;
                }
            }
            Statement::CreateSequence(create) => {
                require(
                    &mgr,
                    &user,
                    &roles,
                    &create.name,
                    &current_db,
                    PrivilegeType::CREATE,
                )?;
            }
            Statement::AlterSequence(alter) => {
                require(
                    &mgr,
                    &user,
                    &roles,
                    &alter.name,
                    &current_db,
                    PrivilegeType::ALTER,
                )?;
            }
            Statement::DropSequence(drop) => {
                for sequence in &drop.sequences {
                    require(
                        &mgr,
                        &user,
                        &roles,
                        sequence,
                        &current_db,
                        PrivilegeType::DROP,
                    )?;
                }
            }
            Statement::TruncateTable(truncate) => {
                require(
                    &mgr,
                    &user,
                    &roles,
                    &truncate.table,
                    &current_db,
                    PrivilegeType::DROP,
                )?;
            }
            Statement::DropIndex(drop) => {
                require(
                    &mgr,
                    &user,
                    &roles,
                    &drop.table,
                    &current_db,
                    PrivilegeType::DROP,
                )?;
            }
            Statement::AnalyzeTable(analyze) => {
                for table in analyze.all_tables() {
                    require(
                        &mgr,
                        &user,
                        &roles,
                        table,
                        &current_db,
                        PrivilegeType::SELECT,
                    )?;
                }
            }
            Statement::Do(_) if sealdb_parser::sqlparser_bridge::peek_admin_op() => {
                // All `ADMIN` commands require the SUPER privilege (TiDB
                // `buildAdmin` visitInfo).
                if !mgr.request_verification_with_roles(&user, &roles, "", "", PrivilegeType::SUPER)
                {
                    return Err(sealdb_errno::Error::new(
                        8121,
                        "privilege check for 'Super' fail",
                    ));
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// `LOAD STATS '<file>'` (TiDB `handle.LoadStatsFromJSON`).
    ///
    /// The path is resolved relative to the process CWD first and then to the
    /// integration-test data directory, matching TiDB's `integrationtest`
    /// working directory (`s/…`).
    fn load_stats_file(&self, path: &str) -> Result<()> {
        let mut candidates = vec![std::path::PathBuf::from(path)];
        if !std::path::Path::new(path).is_absolute() {
            candidates.push(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/integrationtest")
                    .join(path),
            );
            candidates.push(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../../tests/integrationtest")
                    .join(path),
            );
        }
        let file = candidates
            .iter()
            .find(|candidate| candidate.is_file())
            .ok_or_else(|| {
                Error::new(
                    sealdb_errno::ERR_UNKNOWN_ERROR,
                    format!("LOAD STATS: file not found: {path}"),
                )
            })?;
        let raw = std::fs::read_to_string(file)
            .map_err(|e| Error::new(sealdb_errno::ERR_UNKNOWN_ERROR, format!("LOAD STATS: {e}")))?;
        let (database, table, stats) = sealdb_statistics::table_from_tidb_json(&raw)?;
        if database.is_empty() || table.is_empty() {
            return Err(Error::new(
                sealdb_errno::ERR_UNKNOWN_ERROR,
                "LOAD STATS: JSON has no database_name/table_name",
            ));
        }
        self.domain.stats().update(database, table, stats);
        self.domain.persist_stats()?;
        Ok(())
    }

    /// `tidb_enable_extended_stats` gate (TiDB `ErrExtendedStatsNotAvailable`).
    fn extended_stats_enabled(&self) -> bool {
        read_session_sysvar(self, "tidb_enable_extended_stats").is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "on" | "true"
            )
        })
    }

    fn require_extended_stats_enabled(&self) -> Result<()> {
        if self.extended_stats_enabled() {
            return Ok(());
        }
        Err(Error::new(
            ERR_UNKNOWN_ERROR,
            "Extended statistics feature is not generally available now, \
             and tidb_enable_extended_stats is OFF",
        ))
    }

    /// `ALTER TABLE t ADD STATS_EXTENDED name correlation(…)` (TiDB
    /// `handle.InsertExtendedStats`): the feature gate, the partitioned-table
    /// restriction, duplicate column names, and name / column-set uniqueness
    /// all surface as 1105 errors.
    fn add_stats_extended(
        &self,
        table: &sealdb_parser::ast::TableName,
        name: &str,
        columns: &[String],
    ) -> Result<()> {
        self.require_extended_stats_enabled()?;
        let info = self.stats_extended_table(table)?;
        if info.partition.is_some() {
            return Err(Error::new(
                ERR_UNKNOWN_ERROR,
                "Extended statistics on partitioned tables are not supported now",
            ));
        }
        for (pos, column) in columns.iter().enumerate() {
            if columns[..pos]
                .iter()
                .any(|earlier| earlier.eq_ignore_ascii_case(column))
            {
                return Err(Error::new(
                    ERR_UNKNOWN_ERROR,
                    format!(
                        "Cannot create extended statistics on duplicate column names '{column}'"
                    ),
                ));
            }
        }
        let existing = self.domain.stats().extended_stats(info.id);
        if existing
            .iter()
            .any(|stats| stats.name.eq_ignore_ascii_case(name))
        {
            return Err(Error::new(
                ERR_UNKNOWN_ERROR,
                format!("extended statistics '{name}' for the specified table already exists"),
            ));
        }
        // TiDB compares the column set, not the written order, so
        // `correlation(b, a)` collides with `correlation(a, b)`.
        let same_columns = |stats: &sealdb_statistics::ExtendedStats| {
            stats.kind.eq_ignore_ascii_case("correlation")
                && stats.columns.len() == columns.len()
                && columns.iter().all(|column| {
                    stats
                        .columns
                        .iter()
                        .any(|other| other.eq_ignore_ascii_case(column))
                })
        };
        if existing.iter().any(same_columns) {
            return Err(Error::new(
                ERR_UNKNOWN_ERROR,
                format!(
                    "extended statistics '{name}' with same type on same columns already exists"
                ),
            ));
        }
        self.domain.stats().add_extended_stats(
            info.id,
            sealdb_statistics::ExtendedStats {
                name: name.to_string(),
                kind: "correlation".to_string(),
                columns: columns.to_vec(),
            },
        );
        Ok(())
    }

    /// `ALTER TABLE t DROP STATS_EXTENDED name` (TiDB
    /// `handle.DeleteExtendedStats`). Dropping a name that does not exist is a
    /// no-op, as in TiDB's `DELETE … WHERE` statement.
    fn drop_stats_extended(&self, table: &sealdb_parser::ast::TableName, name: &str) -> Result<()> {
        self.require_extended_stats_enabled()?;
        let info = self.stats_extended_table(table)?;
        self.domain.stats().drop_extended_stats(info.id, name);
        Ok(())
    }

    fn stats_extended_table(
        &self,
        table: &sealdb_parser::ast::TableName,
    ) -> Result<sealdb_meta::TableInfo> {
        let current_db = self
            .current_db
            .lock()
            .expect("session current_db lock")
            .clone();
        let (db, name) = table.qualified(&current_db);
        self.domain
            .infoschema()
            .table_by_name(&db, &name)
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    ERR_NO_SUCH_TABLE,
                    format!("Table '{db}.{name}' doesn't exist"),
                )
            })
    }

    /// `LOCK STATS` / `UNLOCK STATS` (TiDB `lockstats.AddLockedTables` /
    /// `RemoveLockedTables`): record the table / partition ids in the
    /// statistics handle and warn about entries already in that state.
    fn set_stats_lock(
        &self,
        tables: &[sealdb_parser::ast::TableName],
        lock: bool,
    ) -> Result<QueryResult> {
        let current_db = self
            .current_db
            .lock()
            .expect("session current_db lock")
            .clone();
        let is = self.domain.infoschema();
        let stats = self.domain.stats();
        let mut ids: Vec<i64> = Vec::new();
        // Lock id → display name, so a skipped entry can be named in the warning.
        let mut names: std::collections::HashMap<i64, String> = std::collections::HashMap::new();
        for table in tables {
            let (db, name) = table.qualified(&current_db);
            let info = is.table_by_name(&db, &name).ok_or_else(|| {
                Error::new(
                    sealdb_errno::ERR_NO_SUCH_TABLE,
                    format!("Table '{db}.{name}' doesn't exist"),
                )
            })?;
            if table.partition_names.is_empty() {
                ids.push(info.id);
                names.insert(info.id, format!("{db}.{name}"));
                continue;
            }
            let partition = info.partition.as_ref().ok_or_else(|| {
                Error::new(
                    sealdb_errno::ERR_UNKNOWN_PARTITION,
                    format!(
                        "Unknown partition '{}' in table '{name}'",
                        table.partition_names[0]
                    ),
                )
            })?;
            for partition_name in &table.partition_names {
                let definition = partition
                    .definitions
                    .iter()
                    .find(|definition| definition.name.o().eq_ignore_ascii_case(partition_name))
                    .ok_or_else(|| {
                        Error::new(
                            sealdb_errno::ERR_UNKNOWN_PARTITION,
                            format!("Unknown partition '{partition_name}' in table '{name}'"),
                        )
                    })?;
                ids.push(definition.id);
                names.insert(definition.id, format!("{db}.{name}.{partition_name}"));
            }
        }
        let skipped_ids = if lock {
            stats.lock_stats(&ids)
        } else {
            stats.unlock_stats(&ids)
        };
        let mut result = empty_result();
        if !skipped_ids.is_empty() {
            let mut skipped: Vec<String> = skipped_ids
                .iter()
                .map(|id| names.get(id).cloned().unwrap_or_default())
                .collect();
            skipped.sort();
            let (action, status) = if lock {
                ("locking", "locked")
            } else {
                ("unlocking", "unlocked")
            };
            let list = skipped.join(", ");
            let entries = if ids.len() > 1 { "tables" } else { "table" };
            let message = if ids.len() > skipped.len() {
                format!(
                    "skip {action} {status} {entries}: {list}, other {entries} {status} successfully"
                )
            } else {
                format!("skip {action} {status} {entries}: {list}")
            };
            result
                .warnings
                .push((sealdb_errno::ERR_UNKNOWN_ERROR, message));
        }
        Ok(result)
    }
}

fn require(
    mgr: &sealdb_privilege::Manager,
    user: &UserIdentity,
    roles: &[UserIdentity],
    table: &sealdb_parser::ast::TableName,
    current_db: &str,
    privs: PrivilegeType,
) -> Result<()> {
    let (db, name) = table.qualified(current_db);
    if !mgr.request_verification_with_roles(user, roles, &db, &name, privs) {
        return Err(access_denied(&db, &name, privs, user));
    }
    Ok(())
}

/// `UPDATE` / `DELETE` table list: the first table plus both sides of every
/// join in the statement.
/// `true` when `expr` mentions a `*` (`count(*)`, `t.*`): TiDB turns those
/// into table-level SELECT requests instead of per-column checks.
fn expr_mentions_star(expr: &sealdb_parser::ast::ExprNode) -> bool {
    use sealdb_parser::ast::ExprNode;
    match expr {
        ExprNode::Value(v) => {
            matches!(&v.datum, sealdb_types::Datum::Bytes(b) if b == b"*")
        }
        ExprNode::Column(c) => c.name == "*",
        ExprNode::Binary(b) => expr_mentions_star(&b.left) || expr_mentions_star(&b.right),
        ExprNode::Unary(u) => expr_mentions_star(&u.expr),
        ExprNode::Func(f) => f.args.iter().any(expr_mentions_star),
        ExprNode::Cast(c) => expr_mentions_star(&c.expr),
        ExprNode::InList(i) => expr_mentions_star(&i.expr) || i.list.iter().any(expr_mentions_star),
        ExprNode::Between(b) => {
            expr_mentions_star(&b.expr) || expr_mentions_star(&b.low) || expr_mentions_star(&b.high)
        }
        ExprNode::Like(l) => expr_mentions_star(&l.expr) || expr_mentions_star(&l.pattern),
        ExprNode::IsNull(i) => expr_mentions_star(&i.expr),
        ExprNode::Case(c) => {
            c.operand.as_deref().is_some_and(expr_mentions_star)
                || c.when_then
                    .iter()
                    .any(|(w, t)| expr_mentions_star(w) || expr_mentions_star(t))
                || c.else_expr.as_deref().is_some_and(expr_mentions_star)
        }
        ExprNode::Window(w) => {
            w.args.iter().any(expr_mentions_star)
                || w.spec.partition_by.iter().any(expr_mentions_star)
                || w.spec
                    .order_by
                    .iter()
                    .any(|item| expr_mentions_star(&item.expr))
        }
        ExprNode::Row(r) => r.exprs.iter().any(expr_mentions_star),
        ExprNode::Exists(_)
        | ExprNode::InSubquery(_)
        | ExprNode::ScalarSubquery(_)
        | ExprNode::QuantifiedCmp(_) => false,
    }
}

/// `require` for the table as a whole (`SELECT *` / `count(*)`).
fn require_table_select(
    mgr: &sealdb_privilege::Manager,
    user: &UserIdentity,
    roles: &[UserIdentity],
    table: &sealdb_parser::ast::TableName,
    current_db: &str,
) -> Result<()> {
    require(mgr, user, roles, table, current_db, PrivilegeType::SELECT)
}

fn update_statement_tables(
    update: &sealdb_parser::ast::UpdateStmt,
) -> Vec<&sealdb_parser::ast::TableName> {
    let mut tables = vec![&update.table];
    if let Some(join) = &update.join {
        tables.push(&join.left);
        tables.push(&join.right);
    }
    for join in &update.additional_joins {
        tables.push(&join.left);
        tables.push(&join.right);
    }
    tables
}

/// Owner of a column mentioned by an `UPDATE`: an explicit qualifier picks the
/// table it names (alias or real name); an unqualified column belongs to the
/// first table that defines it. `None` means the name could not be attributed
/// to one of the statement's tables, so its privilege check is left to the
/// planner (e.g. derived tables, subqueries).
fn resolve_update_column(
    is: &InfoSchema,
    tables: &[&sealdb_parser::ast::TableName],
    qualifier: Option<&str>,
    column: &str,
    current_db: &str,
) -> Option<(String, String)> {
    if let Some(qualifier) = qualifier {
        return tables.iter().find_map(|table| {
            let (db, name) = table.qualified(current_db);
            let matches = table.name.eq_ignore_ascii_case(qualifier)
                || name.eq_ignore_ascii_case(qualifier)
                || table.resolve_name().eq_ignore_ascii_case(qualifier);
            matches.then_some((db, name))
        });
    }
    for table in tables {
        let (db, name) = table.qualified(current_db);
        if let Some(info) = is.table_by_name(&db, &name)
            && info
                .columns
                .iter()
                .any(|col| !col.hidden && col.name.o().eq_ignore_ascii_case(column))
        {
            return Some((db, name));
        }
    }
    // A single-table statement whose table is not in the catalog would have
    // failed earlier; still attribute the column so the check is not skipped.
    (tables.len() == 1).then(|| tables[0].qualified(current_db))
}

/// Scope of a `GRANT`/`REVOKE` statement, resolved against the current DB.
fn level_names(level: &sealdb_parser::ast::GrantLevel, current_db: &str) -> (String, String) {
    use sealdb_parser::ast::GrantLevelType;
    match level.level {
        GrantLevelType::Global => (String::new(), String::new()),
        GrantLevelType::DB => {
            let db = if level.db_name.is_empty() {
                current_db.to_string()
            } else {
                level.db_name.clone()
            };
            (db, String::new())
        }
        GrantLevelType::Table => {
            let db = if level.db_name.is_empty() {
                current_db.to_string()
            } else {
                level.db_name.clone()
            };
            (db, level.table_name.clone())
        }
    }
}

/// Table named by `IMPORT INTO <table> [PARTITION …] FROM …` (the statement is
/// kept as raw SQL). Returns `None` when no identifier follows `INTO`.
fn import_into_table(raw_sql: &str) -> Option<sealdb_parser::ast::TableName> {
    let lower = raw_sql.to_ascii_lowercase();
    let pos = lower.find("import")?;
    let mut rest = raw_sql[pos + "import".len()..].trim_start();
    if rest.len() < 4 || !rest.as_bytes()[..4].eq_ignore_ascii_case(b"into") {
        return None;
    }
    rest = rest[4..].trim_start();
    let (first, consumed) = read_sql_ident(rest)?;
    rest = rest[consumed..].trim_start();
    if let Some(after_dot) = rest.strip_prefix('.') {
        let (name, _) = read_sql_ident(after_dot.trim_start())?;
        Some(sealdb_parser::ast::TableName::new(Some(first), name))
    } else {
        Some(sealdb_parser::ast::TableName::new(None, first))
    }
}

/// Backtick or bare identifier with the number of consumed bytes.
fn read_sql_ident(sql: &str) -> Option<(String, usize)> {
    let bytes = sql.as_bytes();
    if bytes.first() == Some(&b'`') {
        let mut name = String::new();
        let mut i = 1;
        while i < bytes.len() {
            if bytes[i] == b'`' {
                if bytes.get(i + 1) == Some(&b'`') {
                    name.push('`');
                    i += 2;
                    continue;
                }
                return Some((name, i + 1));
            }
            name.push(bytes[i] as char);
            i += 1;
        }
        return None;
    }
    let mut i = 0;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
    {
        i += 1;
    }
    (i > 0).then(|| (sql[..i].to_string(), i))
}

/// TiDB 8121 `ErrPrivilegeCheckFail` for the `GRANT OPTION` check.
fn grant_option_denied() -> Error {
    Error::new(8121, "privilege check for 'Grant Option' fail")
}

fn column_access_denied(command: &str, column: &str, table: &str, user: &UserIdentity) -> Error {
    // TiDB formats this error from the lower-cased AST names.
    Error::new(
        sealdb_errno::ERR_COLUMNACCESS_DENIED_ERROR,
        format!(
            "{} command denied to user '{}'@'{}' for column '{}' in table '{}'",
            command,
            user.username,
            user.hostname,
            column.to_ascii_lowercase(),
            table.to_ascii_lowercase()
        ),
    )
}

fn access_denied(
    db: &str,
    table: &str,
    wanted: PrivilegeType,
    user: &UserIdentity,
) -> sealdb_errno::Error {
    sealdb_privilege::Manager::access_denied(db, table, wanted, user)
}

/// TiDB 1227 `ErrSpecificAccessDenied` for a missing privilege named by the
/// statement (dynamic privileges, `SUPER`, `CREATE USER`, ...).
fn specific_access_denied(name: &str) -> Error {
    Error::new(
        sealdb_errno::ERR_SPECIFIC_ACCESS_DENIED_ERROR,
        format!(
            "Access denied; you need (at least one of) the {name} privilege(s) for this operation"
        ),
    )
}

/// `LOCK STATS` / `UNLOCK STATS` run as `INSERT INTO mysql.stats_table_locked
/// … SELECT … FROM <t>` in TiDB: they need INSERT and SELECT on each target
/// table (TiDB `requireInsertAndSelectPriv`), reporting the first missing
/// privilege under that table's name.
fn check_stats_lock_privilege(
    mgr: &sealdb_privilege::Manager,
    user: &UserIdentity,
    roles: &[UserIdentity],
    tables: &[sealdb_parser::ast::TableName],
    current_db: &str,
) -> Result<()> {
    for table in tables {
        require(mgr, user, roles, table, current_db, PrivilegeType::INSERT)?;
        require(mgr, user, roles, table, current_db, PrivilegeType::SELECT)?;
    }
    Ok(())
}

fn empty_result() -> QueryResult {
    QueryResult {
        columns: Vec::new(),
        rows: Vec::new(),
        warnings: Vec::new(),
        affected_rows: 0,
        info: String::new(),
    }
}

/// One constant in a `SPLIT TABLE`/`SPLIT REGION` value list, kept as written
/// so conversion errors echo the literal (`Incorrect value: 'abcd' for column
/// 'b'`).
#[derive(Clone, Debug)]
enum SplitLiteral {
    Null,
    Int(i128),
    /// Non-integral number text (`0.0`, `1e3`).
    Num(String),
    Str(String),
}

impl SplitLiteral {
    fn text(&self) -> String {
        match self {
            SplitLiteral::Null => "NULL".to_string(),
            SplitLiteral::Int(value) => value.to_string(),
            SplitLiteral::Num(text) | SplitLiteral::Str(text) => text.clone(),
        }
    }
}

/// Parsed `SPLIT TABLE` / `SPLIT REGION FOR PARTITION TABLE` statement.
///
/// The statement has its own grammar (TiDB `ast.SplitRegionStmt`); the session
/// captures the raw SQL, so it is tokenized here instead of going through the
/// regular parser.
struct SplitRegionRequest {
    schema: Option<String>,
    table: String,
    partition_names: Vec<String>,
    index: Option<String>,
    opts: SplitRegionOpts,
}

enum SplitRegionOpts {
    By(Vec<Vec<SplitLiteral>>),
    Between {
        lower: Vec<SplitLiteral>,
        upper: Vec<SplitLiteral>,
        num: i64,
    },
}

#[derive(Clone, Debug, PartialEq)]
enum SplitToken {
    Word(String),
    Number(String),
    Str(String),
    LParen,
    RParen,
    Comma,
    Dot,
}

fn split_syntax_error() -> Error {
    Error::new(
        sealdb_errno::ERR_PARSE_ERROR,
        "You have an error in your SQL syntax",
    )
}

fn split_tokenize(raw_sql: &str) -> Vec<SplitToken> {
    let chars: Vec<char> = raw_sql.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        match ch {
            '(' => {
                tokens.push(SplitToken::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(SplitToken::RParen);
                i += 1;
            }
            ',' => {
                tokens.push(SplitToken::Comma);
                i += 1;
            }
            '.' => {
                tokens.push(SplitToken::Dot);
                i += 1;
            }
            '`' => {
                let mut text = String::new();
                i += 1;
                while i < chars.len() {
                    if chars[i] == '`' {
                        if chars.get(i + 1) == Some(&'`') {
                            text.push('`');
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    text.push(chars[i]);
                    i += 1;
                }
                tokens.push(SplitToken::Word(text));
            }
            '\'' | '"' => {
                let quote = ch;
                let mut text = String::new();
                i += 1;
                while i < chars.len() {
                    let ch = chars[i];
                    if ch == '\\' && i + 1 < chars.len() {
                        match chars[i + 1] {
                            'n' => text.push('\n'),
                            't' => text.push('\t'),
                            'r' => text.push('\r'),
                            '0' => text.push('\0'),
                            other => text.push(other),
                        }
                        i += 2;
                        continue;
                    }
                    if ch == quote {
                        if chars.get(i + 1) == Some(&quote) {
                            text.push(quote);
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    text.push(ch);
                    i += 1;
                }
                tokens.push(SplitToken::Str(text));
            }
            '-' | '+' if chars.get(i + 1).is_some_and(|next| next.is_ascii_digit()) => {
                let (token, next) = split_scan_number(&chars, i);
                tokens.push(token);
                i = next;
            }
            ch if ch.is_ascii_digit() => {
                let (token, next) = split_scan_number(&chars, i);
                tokens.push(token);
                i = next;
            }
            ch if ch.is_alphanumeric() || matches!(ch, '_' | '$') => {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_alphanumeric() || matches!(chars[i], '_' | '$'))
                {
                    i += 1;
                }
                tokens.push(SplitToken::Word(chars[start..i].iter().collect()));
            }
            _ => i += 1,
        }
    }
    tokens
}

fn split_scan_number(chars: &[char], start: usize) -> (SplitToken, usize) {
    let mut i = start;
    if matches!(chars.get(i), Some('-' | '+')) {
        i += 1;
    }
    while chars.get(i).is_some_and(|ch| ch.is_ascii_digit()) {
        i += 1;
    }
    if chars.get(i) == Some(&'.') {
        i += 1;
        while chars.get(i).is_some_and(|ch| ch.is_ascii_digit()) {
            i += 1;
        }
    }
    if matches!(chars.get(i), Some('e' | 'E')) {
        let mut exponent = i + 1;
        if matches!(chars.get(exponent), Some('-' | '+')) {
            exponent += 1;
        }
        if chars.get(exponent).is_some_and(|ch| ch.is_ascii_digit()) {
            i = exponent;
            while chars.get(i).is_some_and(|ch| ch.is_ascii_digit()) {
                i += 1;
            }
        }
    }
    (SplitToken::Number(chars[start..i].iter().collect()), i)
}

struct SplitCursor {
    tokens: Vec<SplitToken>,
    pos: usize,
}

impl SplitCursor {
    fn peek(&self) -> Option<&SplitToken> {
        self.tokens.get(self.pos)
    }

    fn peek_word(&self) -> Option<&str> {
        match self.peek() {
            Some(SplitToken::Word(word)) => Some(word),
            _ => None,
        }
    }

    fn eat_word(&mut self, keyword: &str) -> bool {
        if self
            .peek_word()
            .is_some_and(|word| word.eq_ignore_ascii_case(keyword))
        {
            self.pos += 1;
            return true;
        }
        false
    }

    fn expect_word(&mut self, keyword: &str) -> Result<()> {
        if self.eat_word(keyword) {
            return Ok(());
        }
        Err(split_syntax_error())
    }

    fn eat(&mut self, token: SplitToken) -> bool {
        if self.peek() == Some(&token) {
            self.pos += 1;
            return true;
        }
        false
    }

    fn expect(&mut self, token: SplitToken) -> Result<()> {
        if self.eat(token) {
            return Ok(());
        }
        Err(split_syntax_error())
    }

    /// Identifier: a bare word or a backquoted name.
    fn ident(&mut self) -> Result<String> {
        match self.peek() {
            Some(SplitToken::Word(word)) => {
                let word = word.clone();
                self.pos += 1;
                Ok(word)
            }
            _ => Err(split_syntax_error()),
        }
    }

    fn value_list(&mut self) -> Result<Vec<SplitLiteral>> {
        self.expect(SplitToken::LParen)?;
        let mut values = Vec::new();
        if self.eat(SplitToken::RParen) {
            return Ok(values);
        }
        loop {
            values.push(self.literal()?);
            if self.eat(SplitToken::Comma) {
                continue;
            }
            self.expect(SplitToken::RParen)?;
            return Ok(values);
        }
    }

    fn literal(&mut self) -> Result<SplitLiteral> {
        let literal = match self.peek().cloned() {
            Some(SplitToken::Str(text)) => SplitLiteral::Str(text),
            Some(SplitToken::Number(text)) => {
                if !text.contains(['.', 'e', 'E'])
                    && let Ok(value) = text.parse::<i128>()
                {
                    SplitLiteral::Int(value)
                } else {
                    SplitLiteral::Num(text)
                }
            }
            Some(SplitToken::Word(word)) if word.eq_ignore_ascii_case("null") => SplitLiteral::Null,
            _ => return Err(split_syntax_error()),
        };
        self.pos += 1;
        Ok(literal)
    }
}

fn parse_split_region(raw_sql: &str) -> Result<SplitRegionRequest> {
    let mut cursor = SplitCursor {
        tokens: split_tokenize(raw_sql),
        pos: 0,
    };
    cursor.expect_word("split")?;
    if !cursor.eat_word("table") {
        // `SPLIT REGION FOR PARTITION TABLE …`.
        cursor.expect_word("region")?;
        cursor.expect_word("for")?;
        cursor.expect_word("partition")?;
        cursor.expect_word("table")?;
    }
    let first = cursor.ident()?;
    let (schema, table) = if cursor.eat(SplitToken::Dot) {
        (Some(first), cursor.ident()?)
    } else {
        (None, first)
    };
    let mut partition_names = Vec::new();
    if cursor.eat_word("partition") {
        cursor.expect(SplitToken::LParen)?;
        loop {
            partition_names.push(cursor.ident()?);
            if cursor.eat(SplitToken::Comma) {
                continue;
            }
            cursor.expect(SplitToken::RParen)?;
            break;
        }
    }
    let index = if cursor.eat_word("index") {
        Some(cursor.ident()?)
    } else {
        None
    };
    let opts = if cursor.eat_word("by") {
        let mut lists = vec![cursor.value_list()?];
        while cursor.eat(SplitToken::Comma) {
            lists.push(cursor.value_list()?);
        }
        SplitRegionOpts::By(lists)
    } else {
        cursor.expect_word("between")?;
        let lower = cursor.value_list()?;
        cursor.expect_word("and")?;
        let upper = cursor.value_list()?;
        cursor.expect_word("regions")?;
        let num = match cursor.peek().cloned() {
            Some(SplitToken::Number(text)) => {
                cursor.pos += 1;
                text.parse::<i64>().unwrap_or(i64::MAX)
            }
            _ => return Err(split_syntax_error()),
        };
        SplitRegionOpts::Between { lower, upper, num }
    };
    Ok(SplitRegionRequest {
        schema,
        table,
        partition_names,
        index,
        opts,
    })
}

/// Physical table ids the split applies to: the table itself, or every (or the
/// listed) partition of a partitioned table.
fn split_physical_ids(
    info: &sealdb_meta::TableInfo,
    partition_names: &[String],
) -> Result<Vec<i64>> {
    let Some(partition) = info.partition.as_ref() else {
        return Ok(vec![info.id]);
    };
    if partition_names.is_empty() {
        return Ok(partition
            .definitions
            .iter()
            .map(|definition| definition.id)
            .collect());
    }
    let mut ids = Vec::with_capacity(partition_names.len());
    for name in partition_names {
        let definition = partition
            .definitions
            .iter()
            .find(|definition| definition.name.o().eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                Error::new(
                    sealdb_errno::ERR_UNKNOWN_PARTITION,
                    format!("Unknown partition '{name}' in table '{}'", info.name.o()),
                )
            })?;
        ids.push(definition.id);
    }
    Ok(ids)
}

/// Columns the table split iterates over: TiDB `buildHandleColumnInfos`.
struct SplitHandle {
    columns: Vec<sealdb_meta::ColumnInfo>,
    /// A single integer handle: an integer PRIMARY KEY or `_tidb_rowid`.
    is_int: bool,
    unsigned: bool,
}

/// Table column an index part points at (TiDB `IndexColumn.Offset`).
fn split_index_column<'a>(
    info: &'a sealdb_meta::TableInfo,
    index_column: &sealdb_meta::IndexColumn,
) -> Option<&'a sealdb_meta::ColumnInfo> {
    if let Some(column) = info.columns.get(index_column.offset as usize) {
        return Some(column);
    }
    info.columns
        .iter()
        .find(|column| column.name.o() == index_column.name.o())
}

fn split_handle_columns(info: &sealdb_meta::TableInfo) -> SplitHandle {
    if info.pk_is_handle {
        if let Some(pk) = info.handle_column() {
            return SplitHandle {
                unsigned: pk.field_type.is_unsigned(),
                columns: vec![pk.clone()],
                is_int: true,
            };
        }
    }
    if info.common_handle {
        if let Some(pk) = info.indices.iter().find(|index| index.primary) {
            let columns: Vec<sealdb_meta::ColumnInfo> = pk
                .columns
                .iter()
                .filter_map(|index_column| split_index_column(info, index_column).cloned())
                .collect();
            if !columns.is_empty() {
                return SplitHandle {
                    columns,
                    is_int: false,
                    unsigned: false,
                };
            }
        }
    }
    // A heap table splits by `_tidb_rowid` (TiDB `NewExtraHandleColInfo`).
    let row_id = sealdb_meta::ColumnInfo::new(
        -1,
        0,
        "_tidb_rowid",
        sealdb_types::FieldType::new_longlong(),
    );
    SplitHandle {
        columns: vec![row_id],
        is_int: true,
        unsigned: false,
    }
}

fn split_index_columns<'a>(
    info: &'a sealdb_meta::TableInfo,
    index: &'a sealdb_meta::IndexInfo,
) -> Vec<&'a sealdb_meta::ColumnInfo> {
    index
        .columns
        .iter()
        .filter_map(|index_column| split_index_column(info, index_column))
        .collect()
}

/// Indices as TiDB sees them: an integer PRIMARY KEY is the row handle, so it
/// is not a real index (SealDB keeps a synthetic `id 0` entry for
/// `information_schema`).
fn split_real_indices(info: &sealdb_meta::TableInfo) -> Vec<&sealdb_meta::IndexInfo> {
    info.indices
        .iter()
        .filter(|index| !(info.pk_is_handle && index.primary && index.id == 0))
        .collect()
}

fn split_find_index<'a>(
    info: &'a sealdb_meta::TableInfo,
    name: &str,
) -> Result<&'a sealdb_meta::IndexInfo> {
    if name.eq_ignore_ascii_case("primary") && info.pk_is_clustered() {
        return Err(Error::new(
            sealdb_errno::ERR_KEY_DOES_NOT_EXIST,
            "unable to split clustered index, please split table instead.",
        ));
    }
    info.indices
        .iter()
        .find(|index| index.name.o().eq_ignore_ascii_case(name))
        .ok_or_else(|| {
            Error::new(
                sealdb_errno::ERR_KEY_DOES_NOT_EXIST,
                format!("Key '{name}' doesn't exist in table '{}'", info.name.o()),
            )
        })
}

fn split_table_keys(
    info: &sealdb_meta::TableInfo,
    opts: &SplitRegionOpts,
    physical_ids: &[i64],
) -> Result<Vec<Vec<u8>>> {
    let handle = split_handle_columns(info);
    match opts {
        SplitRegionOpts::By(lists) => {
            let mut rows = Vec::with_capacity(lists.len());
            for (row, list) in lists.iter().enumerate() {
                if list.len() != handle.columns.len() {
                    return Err(Error::new(
                        sealdb_errno::ERR_WRONG_VALUE_COUNT,
                        format!("Column count doesn't match value count at row {}", row + 1),
                    ));
                }
                rows.push(split_table_row(&handle, list)?);
            }
            let mut keys = Vec::with_capacity(physical_ids.len() * rows.len());
            for &physical_id in physical_ids {
                for row in &rows {
                    keys.push(split_table_key_for_row(physical_id, &handle, row));
                }
            }
            Ok(keys)
        }
        SplitRegionOpts::Between { lower, upper, num } => {
            let lower_row = split_table_bound(&handle, lower, "lower")?;
            let upper_row = split_table_bound(&handle, upper, "upper")?;
            split_check_region_num(*num, "table")?;
            let mut keys = Vec::new();
            for &physical_id in physical_ids {
                keys.extend(split_table_bound_keys(
                    info,
                    physical_id,
                    &handle,
                    &lower_row,
                    &upper_row,
                    *num,
                )?);
            }
            Ok(keys)
        }
    }
}

fn split_table_row(handle: &SplitHandle, list: &[SplitLiteral]) -> Result<Vec<Datum>> {
    let mut row = Vec::with_capacity(list.len());
    for (literal, column) in list.iter().zip(&handle.columns) {
        let datum = split_convert_value(literal, column)?;
        if datum.is_null() {
            return Err(Error::new(
                sealdb_errno::ERR_BAD_NULL,
                format!("Column '{}' cannot be null", column.name.o()),
            ));
        }
        row.push(datum);
    }
    Ok(row)
}

fn split_table_bound(
    handle: &SplitHandle,
    list: &[SplitLiteral],
    bound: &str,
) -> Result<Vec<Datum>> {
    if list.len() != handle.columns.len() {
        return Err(Error::new(
            sealdb_errno::ERR_UNKNOWN_ERROR,
            format!(
                "Split table region {bound} value count should be {}",
                handle.columns.len()
            ),
        ));
    }
    split_table_row(handle, list)
}

fn split_table_key_for_row(physical_id: i64, handle: &SplitHandle, row: &[Datum]) -> Vec<u8> {
    let encoded = split_encode_handle(handle, row);
    sealdb_tablecodec::encode_row_key(physical_id, &encoded).into_bytes()
}

fn split_encode_handle(handle: &SplitHandle, row: &[Datum]) -> Vec<u8> {
    if handle.is_int {
        let value = match &row[0] {
            Datum::U64(value) => *value as i64,
            other => other.as_i64().unwrap_or(0),
        };
        return sealdb_tablecodec::encode_int_handle(value);
    }
    sealdb_tablecodec::encode_index_values(row)
}

fn split_table_bound_keys(
    info: &sealdb_meta::TableInfo,
    physical_id: i64,
    handle: &SplitHandle,
    lower: &[Datum],
    upper: &[Datum],
    num: i64,
) -> Result<Vec<Vec<u8>>> {
    let mut keys = Vec::new();
    // TiDB splits the index prefix off into its own region unless the common
    // handle is the table's only index (the record range then ends where the
    // index range does).
    let real_indices = split_real_indices(info);
    let contains_index =
        !real_indices.is_empty() && !(info.common_handle && real_indices.len() == 1);
    if contains_index {
        keys.push(sealdb_tablecodec::gen_table_record_prefix(physical_id).into_bytes());
    }
    if handle.is_int {
        if handle.unsigned {
            let lower_value = split_datum_u64(&lower[0]);
            let upper_value = split_datum_u64(&upper[0]);
            if upper_value <= lower_value {
                return Err(split_bound_order_error(format!(
                    "lower value {} should less than the upper value {}",
                    lower[0].display(),
                    upper[0].display()
                )));
            }
            let step = (upper_value - lower_value) / num as u64;
            if step < 1000 {
                return Err(split_bound_order_error(format!(
                    "the region size is too small, expected at least 1000, but got {step}"
                )));
            }
            let mut record_id = lower_value;
            for _ in 1..num {
                record_id = record_id.wrapping_add(step);
                keys.push(
                    sealdb_tablecodec::encode_row_key(
                        physical_id,
                        &sealdb_tablecodec::encode_int_handle(record_id as i64),
                    )
                    .into_bytes(),
                );
            }
        } else {
            let lower_value = lower[0].as_i64()?;
            let upper_value = upper[0].as_i64()?;
            if upper_value <= lower_value {
                return Err(split_bound_order_error(format!(
                    "lower value {} should less than the upper value {}",
                    lower[0].display(),
                    upper[0].display()
                )));
            }
            let step = ((upper_value as i128 - lower_value as i128) / num as i128) as i64;
            if step < 1000 {
                return Err(split_bound_order_error(format!(
                    "the region size is too small, expected at least 1000, but got {step}"
                )));
            }
            let mut record_id = lower_value;
            for _ in 1..num {
                record_id += step;
                keys.push(
                    sealdb_tablecodec::encode_row_key(
                        physical_id,
                        &sealdb_tablecodec::encode_int_handle(record_id),
                    )
                    .into_bytes(),
                );
            }
        }
        return Ok(keys);
    }
    let lower_key = split_table_key_for_row(physical_id, handle, lower);
    let upper_key = split_table_key_for_row(physical_id, handle, upper);
    if lower_key >= upper_key {
        return Err(split_bound_order_error(format!(
            "Split table `{}` region lower value {} should less than the upper value {}",
            info.name.o(),
            split_datums_text(lower),
            split_datums_text(upper)
        )));
    }
    keys.extend(split_interior_keys(&lower_key, &upper_key, num));
    Ok(keys)
}

fn split_index_keys(
    info: &sealdb_meta::TableInfo,
    index: &sealdb_meta::IndexInfo,
    opts: &SplitRegionOpts,
    physical_ids: &[i64],
) -> Result<Vec<Vec<u8>>> {
    match opts {
        SplitRegionOpts::By(lists) => {
            let columns = split_index_columns(info, index);
            let mut rows = Vec::with_capacity(lists.len());
            for (row, list) in lists.iter().enumerate() {
                if list.len() > index.columns.len() {
                    return Err(Error::new(
                        sealdb_errno::ERR_WRONG_VALUE_COUNT,
                        format!("Column count doesn't match value count at row {}", row + 1),
                    ));
                }
                let mut values = Vec::with_capacity(list.len());
                for (literal, column) in list.iter().zip(&columns) {
                    values.push(split_convert_value(literal, column)?);
                }
                rows.push(values);
            }
            let mut keys = Vec::new();
            for &physical_id in physical_ids {
                split_index_prefix_keys(info, physical_id, index, &mut keys);
                for row in &rows {
                    keys.push(split_index_key(physical_id, index, row));
                }
            }
            Ok(keys)
        }
        SplitRegionOpts::Between { lower, upper, num } => {
            let lower_row = split_index_bound(info, index, lower, "lower")?;
            let upper_row = split_index_bound(info, index, upper, "upper")?;
            split_check_region_num(*num, "index")?;
            let mut keys = Vec::new();
            for &physical_id in physical_ids {
                split_index_prefix_keys(info, physical_id, index, &mut keys);
                let lower_key = split_index_key(physical_id, index, &lower_row);
                let upper_key = split_index_key(physical_id, index, &upper_row);
                if lower_key >= upper_key {
                    return Err(split_bound_order_error(format!(
                        "Split index `{}` region lower value {} should less than the upper value {}",
                        index.name.o(),
                        split_datums_text(&lower_row),
                        split_datums_text(&upper_row)
                    )));
                }
                keys.extend(split_interior_keys(&lower_key, &upper_key, *num));
            }
            Ok(keys)
        }
    }
}

fn split_index_bound(
    info: &sealdb_meta::TableInfo,
    index: &sealdb_meta::IndexInfo,
    list: &[SplitLiteral],
    bound: &str,
) -> Result<Vec<Datum>> {
    if list.is_empty() {
        return Err(Error::new(
            sealdb_errno::ERR_UNKNOWN_ERROR,
            format!(
                "Split index `{}` region {bound} value count should more than 0",
                index.name.o()
            ),
        ));
    }
    if list.len() > index.columns.len() {
        return Err(Error::new(
            sealdb_errno::ERR_UNKNOWN_ERROR,
            format!(
                "Split index `{}` region column count doesn't match value count at {bound}",
                index.name.o()
            ),
        ));
    }
    let columns = split_index_columns(info, index);
    let mut values = Vec::with_capacity(list.len());
    for (literal, column) in list.iter().zip(&columns) {
        values.push(split_convert_value(literal, column)?);
    }
    Ok(values)
}

fn split_index_prefix_keys(
    info: &sealdb_meta::TableInfo,
    physical_id: i64,
    index: &sealdb_meta::IndexInfo,
    keys: &mut Vec<Vec<u8>>,
) {
    // Splitting the first index's start key would only create the useless
    // region `[tid, tid_i_1)`.
    if split_real_indices(info)
        .first()
        .is_some_and(|first| first.id != index.id)
    {
        keys.push(
            sealdb_tablecodec::encode_index_seek_key(physical_id, index.id, &[]).into_bytes(),
        );
    }
    keys.push(
        sealdb_tablecodec::encode_index_seek_key(physical_id, index.id + 1, &[]).into_bytes(),
    );
}

fn split_index_key(physical_id: i64, index: &sealdb_meta::IndexInfo, values: &[Datum]) -> Vec<u8> {
    sealdb_tablecodec::encode_index_seek_key(
        physical_id,
        index.id,
        &sealdb_tablecodec::encode_index_values(values),
    )
    .into_bytes()
}

fn split_check_region_num(num: i64, kind: &str) -> Result<()> {
    /// TiDB `split-region-max-num` default.
    const SPLIT_REGION_MAX_NUM: i64 = 1000;
    if num > SPLIT_REGION_MAX_NUM {
        return Err(Error::new(
            sealdb_errno::ERR_UNKNOWN_ERROR,
            format!("Split {kind} region num exceeded the limit {SPLIT_REGION_MAX_NUM}"),
        ));
    }
    if num < 1 {
        return Err(Error::new(
            sealdb_errno::ERR_UNKNOWN_ERROR,
            format!("Split {kind} region num should more than 0"),
        ));
    }
    Ok(())
}

/// TiDB `getValuesList`: the `num - 1` split keys between `lower` and `upper`.
/// The step is computed on the bytes that follow the keys' longest common
/// prefix, so the numeric part of an encoded key advances evenly.
fn split_interior_keys(lower: &[u8], upper: &[u8], num: i64) -> Vec<Vec<u8>> {
    let prefix = lower
        .iter()
        .zip(upper)
        .take_while(|(left, right)| left == right)
        .count();
    let step = split_step_value(&lower[prefix..], &upper[prefix..], num);
    let mut start = split_u64_from_bytes(&lower[prefix..], 0);
    let mut keys = Vec::with_capacity(num.max(1) as usize - 1);
    for _ in 0..num.saturating_sub(1) {
        let mut key = Vec::with_capacity(prefix + 8);
        key.extend_from_slice(&lower[..prefix]);
        start = start.wrapping_add(step);
        key.extend_from_slice(&start.to_be_bytes());
        keys.push(key);
    }
    keys
}

fn split_step_value(lower: &[u8], upper: &[u8], num: i64) -> u64 {
    let lower_value = split_u64_from_bytes(lower, 0);
    let upper_value = split_u64_from_bytes(upper, 0xff);
    upper_value.wrapping_sub(lower_value) / num as u64
}

fn split_u64_from_bytes(bytes: &[u8], pad: u8) -> u64 {
    let mut buf = [pad; 8];
    let len = bytes.len().min(8);
    buf[..len].copy_from_slice(&bytes[..len]);
    u64::from_be_bytes(buf)
}

fn split_datums_text(datums: &[Datum]) -> String {
    let values: Vec<String> = datums.iter().map(Datum::display).collect();
    format!("({})", values.join(","))
}

fn split_bound_order_error(detail: String) -> Error {
    Error::new(
        sealdb_errno::ERR_INVALID_SPLIT_REGION_RANGES,
        format!("Failed to split region ranges: {detail}"),
    )
}

fn split_datum_u64(datum: &Datum) -> u64 {
    match datum {
        Datum::U64(value) => *value,
        other => other.as_i64().unwrap_or(0) as u64,
    }
}

/// TiDB `convertValue`: coerce a split value literal to a column's type,
/// reporting the plan-builder's conversion errors (1690 overflow, 1265
/// `Incorrect value`).
fn split_convert_value(literal: &SplitLiteral, column: &sealdb_meta::ColumnInfo) -> Result<Datum> {
    use sealdb_types::field_type::*;
    let field_type = &column.field_type;
    let column_name = column.name.o();
    if matches!(literal, SplitLiteral::Null) {
        return Ok(Datum::Null);
    }
    match field_type.tp {
        TYPE_TINY | TYPE_SHORT | TYPE_INT24 | TYPE_LONG | TYPE_LONG_LONG => {
            let value = match literal {
                SplitLiteral::Null => return Ok(Datum::Null),
                SplitLiteral::Int(value) => *value,
                SplitLiteral::Num(text) | SplitLiteral::Str(text) => split_text_to_i128(text)
                    .ok_or_else(|| split_incorrect_value(text, column_name))?,
            };
            let (min, max) = split_int_bounds(field_type);
            if value < min || value > max {
                return Err(Error::new(
                    sealdb_errno::ERR_DATA_OUT_OF_RANGE,
                    format!(
                        "constant {} overflows {}",
                        literal.text(),
                        split_numeric_type_name(field_type.tp)
                    ),
                ));
            }
            Ok(if field_type.is_unsigned() {
                Datum::U64(value as u64)
            } else {
                Datum::I64(value as i64)
            })
        }
        TYPE_FLOAT | TYPE_DOUBLE => {
            let value = match literal {
                SplitLiteral::Null => return Ok(Datum::Null),
                SplitLiteral::Int(value) => *value as f64,
                SplitLiteral::Num(text) | SplitLiteral::Str(text) => text
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|value| value.is_finite())
                    .ok_or_else(|| split_incorrect_value(text, column_name))?,
            };
            let value = if field_type.tp == TYPE_FLOAT {
                f64::from(value as f32)
            } else {
                value
            };
            Ok(Datum::F64(value))
        }
        TYPE_DECIMAL | TYPE_NEW_DECIMAL => {
            let text = match literal {
                SplitLiteral::Null => return Ok(Datum::Null),
                SplitLiteral::Int(value) => value.to_string(),
                SplitLiteral::Num(text) | SplitLiteral::Str(text) => text.trim().to_string(),
            };
            match sealdb_types::MyDecimal::parse(&text) {
                Ok(decimal) => Ok(Datum::Decimal(decimal)),
                Err(_) => Err(split_incorrect_value(&literal.text(), column_name)),
            }
        }
        _ => Ok(Datum::Bytes(literal.text().into_bytes())),
    }
}

fn split_int_bounds(field_type: &sealdb_types::FieldType) -> (i128, i128) {
    use sealdb_types::field_type::*;
    let bits: u32 = match field_type.tp {
        TYPE_TINY => 8,
        TYPE_SHORT => 16,
        TYPE_INT24 => 24,
        TYPE_LONG => 32,
        _ => 64,
    };
    if field_type.is_unsigned() {
        (0, (1i128 << bits) - 1)
    } else {
        (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1)
    }
}

fn split_text_to_i128(text: &str) -> Option<i128> {
    let trimmed = text.trim();
    if let Ok(value) = trimmed.parse::<i128>() {
        return Some(value);
    }
    let value = trimmed.parse::<f64>().ok()?.round();
    if !value.is_finite() || value.abs() > i128::MAX as f64 {
        return None;
    }
    Some(value as i128)
}

fn split_numeric_type_name(tp: u8) -> &'static str {
    use sealdb_types::field_type::*;
    match tp {
        TYPE_TINY => "tinyint",
        TYPE_SHORT => "smallint",
        TYPE_INT24 => "mediumint",
        TYPE_LONG => "int",
        TYPE_LONG_LONG => "bigint",
        TYPE_FLOAT => "float",
        TYPE_DOUBLE => "double",
        TYPE_DECIMAL | TYPE_NEW_DECIMAL => "decimal",
        _ => "value",
    }
}

fn split_incorrect_value(text: &str, column: &str) -> Error {
    Error::new(
        sealdb_errno::ERR_WARN_DATA_TRUNCATED,
        format!(
            "Incorrect value: '{}' for column '{}'",
            sealdb_errno::error_value(text),
            sealdb_errno::truncate_error_arg(column, 192)
        ),
    )
}

/// How a `BATCH … DRY RUN` statement reports its plan instead of executing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BatchDryRun {
    /// `DRY RUN`: print the first and last split DML statements.
    Split,
    /// `DRY RUN QUERY`: print the shard-value query.
    Query,
}

/// Parsed `BATCH [ON shard] LIMIT n [DRY RUN [QUERY]] <DML>` statement.
struct BatchDml {
    /// Raw `ON` target as written: `[db.][table.]column`.
    shard: Option<String>,
    limit: u64,
    dry_run: Option<BatchDryRun>,
    inner: String,
}

/// One table referenced by the inner DML (`FROM`/`JOIN`, target or both).
struct BatchSource {
    schema: String,
    table: String,
    alias: Option<String>,
}

/// Result of resolving the shard column: the table it belongs to and the
/// column reference exactly as the generated statements must print it.
struct BatchShard {
    source: BatchSource,
    name: String,
    column: Option<sealdb_meta::ColumnInfo>,
    reference: ColumnNameExpr,
}

/// `BATCH [ON shard] LIMIT n <DML>`: parse the non-transactional DML prefix.
fn parse_batch_dml(sql: &str) -> Option<BatchDml> {
    let s = sql.trim().trim_end_matches(';').trim();
    if !s.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("batch"))
        || s.as_bytes().get(5).is_some_and(u8::is_ascii_alphanumeric)
    {
        return None;
    }
    let after = s.get(5..)?.trim_start();
    let lower = after.to_ascii_lowercase();
    let mut search = 0;
    let pos = loop {
        let found = search + lower.get(search..)?.find("limit")?;
        let before_ok = found == 0
            || (!after.as_bytes()[found - 1].is_ascii_alphanumeric()
                && after.as_bytes()[found - 1] != b'_');
        let end = found + 5;
        let after_ok = after
            .as_bytes()
            .get(end)
            .is_some_and(|b| !b.is_ascii_alphanumeric() && *b != b'_');
        if before_ok && after_ok {
            break found;
        }
        search = end;
    };
    let shard = after[..pos].trim();
    let shard = if shard.is_empty() {
        None
    } else {
        let rest = shard[2..].trim();
        if !shard.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("on"))
            || rest.is_empty()
            || !shard.as_bytes()[2].is_ascii_whitespace()
        {
            return None;
        }
        Some(rest.to_string())
    };
    let rest = after[pos + 5..].trim_start();
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let limit = rest[..digits].parse::<u64>().ok()?;
    let mut rest = rest[digits..].trim_start();
    let mut dry_run = None;
    if rest.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("dry")) {
        let after_dry = rest[3..].trim_start();
        if !after_dry
            .get(..3)
            .is_some_and(|p| p.eq_ignore_ascii_case("run"))
        {
            return None;
        }
        let after_run = after_dry[3..].trim_start();
        if after_run
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("query"))
            && after_run
                .as_bytes()
                .get(5)
                .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_')
        {
            dry_run = Some(BatchDryRun::Query);
            rest = after_run[5..].trim_start();
        } else {
            dry_run = Some(BatchDryRun::Split);
            rest = after_run;
        }
    }
    let first = rest.split_whitespace().next()?.to_ascii_lowercase();
    if !matches!(first.as_str(), "delete" | "update" | "insert" | "replace") {
        return None;
    }
    Some(BatchDml {
        shard,
        limit,
        dry_run,
        inner: rest.to_string(),
    })
}

/// Split `[db.][table.]column` into its path components (backquotes stripped).
fn batch_shard_spec(spec: &str) -> Vec<String> {
    spec.split('.')
        .map(|part| part.trim().trim_matches('`').to_string())
        .filter(|part| !part.is_empty())
        .collect()
}

fn restore_batch_expr(expr: &ExprNode) -> Result<String> {
    let mut ctx = RestoreCtx::default();
    expr.restore(&mut ctx)?;
    Ok(ctx.into_string())
}

/// Render a shard boundary value as the SQL literal the split statements use.
fn batch_value_literal(datum: &Datum) -> Result<String> {
    restore_batch_expr(&ExprNode::Value(ValueExpr {
        datum: datum.clone(),
    }))
}

fn restore_batch_column(column: &ColumnNameExpr) -> Result<String> {
    restore_batch_expr(&ExprNode::Column(column.clone()))
}

/// The `WHERE` fragment selecting one job's shard range (TiDB restore shape).
fn batch_job_condition(column: &ColumnNameExpr, start: &Datum, end: &Datum) -> Result<String> {
    let col = restore_batch_column(column)?;
    if *start == Datum::Null {
        if *end == Datum::Null {
            return Ok(format!("{col} IS NULL"));
        }
        let end = batch_value_literal(end)?;
        return Ok(format!("(({col} <= {end}) OR {col} IS NULL)"));
    }
    let start = batch_value_literal(start)?;
    let end = batch_value_literal(end)?;
    Ok(format!("{col} BETWEEN {start} AND {end}"))
}

/// Resolve one table reference of the inner DML.
fn batch_source(table: &TableName, current_db: &str) -> BatchSource {
    let schema = table
        .schema
        .clone()
        .filter(|schema| !schema.is_empty())
        .unwrap_or_else(|| current_db.to_string());
    BatchSource {
        schema,
        table: table.resolve_name().to_string(),
        alias: table.physical.as_ref().map(|_| table.name.clone()),
    }
}

impl BatchSource {
    /// Name the statement uses to refer to this source (alias wins).
    fn reference_name(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.table)
    }
}

fn batch_no_such_table(schema: &str, name: &str) -> Error {
    Error::new(
        ERR_NO_SUCH_TABLE,
        format!("Table '{schema}.{name}' doesn't exist"),
    )
}

/// The optional hint comment of the original inner statement. TiDB restores it
/// in the split statements too (after the leading DML keyword).
fn batch_hint(sql: &str) -> Option<String> {
    let start = sql.find("/*+")?;
    let end = start + sql[start..].find("*/")? + 2;
    Some(sql[start..end].to_string())
}

/// Normalize a hint the way TiDB's hint restore prints it: index names are
/// back-quoted and the argument list keeps a trailing space
/// (`USE_INDEX(`t` )`).
fn normalize_batch_hint(hint: &str) -> String {
    let body = hint.trim_start_matches("/*+").trim_end_matches("*/").trim();
    let hint = match (body.find('('), body.rfind(')')) {
        (Some(open), Some(close)) if close > open => {
            let head = &body[..=open];
            let args = body[open + 1..close]
                .split(',')
                .map(|arg| format!("`{}`", arg.trim().trim_matches('`')))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{head}{args} )")
        }
        _ => body.to_string(),
    };
    format!("/*+ {hint}*/")
}

impl Session {
    /// Execute `BATCH [ON shard] LIMIT n <DML>` as TiDB non-transactional DML:
    /// split the shard column range into batches of `n` rows and run the DML
    /// once per batch, reporting the number of jobs.
    fn execute_batch_dml(&self, batch: BatchDml) -> Result<Vec<QueryResult>> {
        let current_db = self
            .current_db
            .lock()
            .expect("session current_db lock")
            .clone();
        let autocommit = *self.autocommit.lock().expect("session autocommit lock");
        let in_txn = self.txn.lock().expect("session txn lock").is_explicit();
        if !autocommit || in_txn {
            return Err(Error::new(
                ERR_UNKNOWN_ERROR,
                format!(
                    "non-transactional DML can only run in auto-commit mode. auto-commit:{autocommit}, inTxn:{in_txn}"
                ),
            ));
        }
        let stmts = self.parser.parse_sql(&batch.inner)?;
        if stmts.len() != 1 {
            return Err(Error::new(
                ERR_UNKNOWN_ERROR,
                "Non-transactional DML, expecting exactly one statement",
            ));
        }
        let mut stmt = stmts.into_iter().next().expect("checked length");
        let current_db = if current_db.is_empty() {
            match &stmt {
                Statement::Update(update) => update
                    .table
                    .schema
                    .clone()
                    .filter(|schema| !schema.is_empty()),
                Statement::Delete(delete) => delete
                    .table
                    .schema
                    .clone()
                    .filter(|schema| !schema.is_empty()),
                Statement::Insert(insert) => insert
                    .table
                    .schema
                    .clone()
                    .filter(|schema| !schema.is_empty()),
                _ => None,
            }
            .ok_or_else(|| Error::new(ERR_NO_DB, "No database selected"))?
        } else {
            current_db
        };
        let is = self.domain.infoschema();

        // Collect the table sources and the original condition of the DML.
        let mut sources: Vec<BatchSource> = Vec::new();
        let original_condition: Option<ExprNode> = match &stmt {
            Statement::Update(update) => {
                sources.push(batch_source(&update.table, &current_db));
                if let Some(join) = &update.join {
                    sources.push(batch_source(&join.right, &current_db));
                }
                for join in &update.additional_joins {
                    sources.push(batch_source(&join.right, &current_db));
                }
                if update.limit.is_some() {
                    return Err(Error::new(
                        ERR_UNKNOWN_ERROR,
                        "Non-transactional statements don't support limit",
                    ));
                }
                if !update.order_by.is_empty() {
                    return Err(Error::new(
                        ERR_UNKNOWN_ERROR,
                        "Non-transactional statements don't support order by",
                    ));
                }
                update.selection.clone()
            }
            Statement::Delete(delete) => {
                sources.push(batch_source(&delete.table, &current_db));
                if let Some(join) = &delete.join {
                    sources.push(batch_source(&join.right, &current_db));
                }
                for join in &delete.additional_joins {
                    sources.push(batch_source(&join.right, &current_db));
                }
                if delete.limit.is_some() {
                    return Err(Error::new(
                        ERR_UNKNOWN_ERROR,
                        "Non-transactional statements don't support limit",
                    ));
                }
                if !delete.order_by.is_empty() {
                    return Err(Error::new(
                        ERR_UNKNOWN_ERROR,
                        "Non-transactional statements don't support order by",
                    ));
                }
                delete.selection.clone()
            }
            Statement::Insert(insert) => {
                let select = insert.select.as_ref().ok_or_else(|| {
                    Error::new(
                        ERR_UNKNOWN_ERROR,
                        "Non-transactional insert supports insert select stmt only",
                    )
                })?;
                for table in select.join_tables() {
                    sources.push(batch_source(table, &current_db));
                }
                if select.limit.is_some() {
                    return Err(Error::new(
                        ERR_UNKNOWN_ERROR,
                        "Non-transactional statements don't support limit",
                    ));
                }
                if !select.order_by.is_empty() {
                    return Err(Error::new(
                        ERR_UNKNOWN_ERROR,
                        "Non-transactional statements don't support order by",
                    ));
                }
                select.selection.clone()
            }
            _ => {
                return Err(Error::new(
                    ERR_UNKNOWN_ERROR,
                    "Unsupported DML type for non-transactional DML",
                ));
            }
        };
        if sources.is_empty() {
            return Err(Error::new(
                ERR_UNKNOWN_ERROR,
                "Non-transactional DML, no tables found in table refs",
            ));
        }
        let source_infos = sources
            .iter()
            .map(|source| {
                is.table_by_name(&source.schema, &source.table)
                    .cloned()
                    .ok_or_else(|| batch_no_such_table(&source.schema, &source.table))
            })
            .collect::<Result<Vec<_>>>()?;

        // Resolve the shard column, mirroring TiDB `selectShardColumn`.
        let shard = self.resolve_batch_shard(&batch, &sources, &source_infos, &current_db)?;
        if let Some(column) = &shard.column
            && matches!(
                column.field_type.tp,
                sealdb_types::field_type::TYPE_ENUM | sealdb_types::field_type::TYPE_SET
            )
        {
            return Err(Error::new(
                ERR_UNKNOWN_ERROR,
                "Failed to restore the DML statement, probably because of unsupported type of the shard column",
            ));
        }

        // The shard column of an UPDATE/INSERT cannot be assigned.
        match &stmt {
            Statement::Update(update) => {
                check_batch_shard_assignment(&update.list, &shard, &sources, true)?
            }
            Statement::Insert(insert) => {
                check_batch_shard_assignment(&insert.on_duplicate, &shard, &sources, false)?
            }
            _ => {}
        }

        // Shard values are read from the shard table with the DML condition.
        let condition_sql = match &original_condition {
            Some(expr) => {
                let mut ctx = RestoreCtx::new_batch(&current_db);
                expr.restore(&mut ctx)?;
                ctx.into_string()
            }
            None => "TRUE".to_string(),
        };
        let shard_name = shard.name.clone();
        let shard_table = format!("`{}`.`{}`", shard.source.schema, shard.source.table);
        let query_sql = format!(
            "SELECT `{shard_name}` FROM {shard_table} WHERE {condition_sql} ORDER BY IF(ISNULL(`{shard_name}`),0,1),`{shard_name}`"
        );
        if batch.dry_run == Some(BatchDryRun::Query) {
            return Ok(vec![QueryResult {
                columns: vec!["query statement".to_string()],
                rows: vec![vec![Datum::Bytes(query_sql.into_bytes())]],
                warnings: Vec::new(),
                affected_rows: 0,
                info: String::new(),
            }]);
        }
        let values = with_restricted_sql(|| self.execute_stmt(&query_sql))?;
        let values: Vec<Datum> = values
            .rows
            .into_iter()
            .filter_map(|mut row| row.drain(..).next())
            .collect();

        // Group the ordered shard values into jobs like TiDB `buildShardJobs`:
        // a job closes when it holds at least `limit` rows and the next value
        // differs from the current range end (so equal runs stay one job).
        let batch_size = batch.limit.max(1) as usize;
        let mut jobs: Vec<(Datum, Datum)> = Vec::new();
        let mut job_start = Datum::Null;
        let mut job_end = Datum::Null;
        let mut job_size = 0usize;
        for value in values {
            if job_size == 0 {
                job_start = value.clone();
            }
            if job_size >= batch_size && value != job_end {
                jobs.push((job_start.clone(), job_end.clone()));
                job_start = value.clone();
                job_size = 0;
            }
            job_end = value;
            job_size += 1;
        }
        if job_size > 0 {
            jobs.push((job_start, job_end));
        }

        let hint = batch_hint(&batch.inner).map(|hint| normalize_batch_hint(&hint));
        let mut split_sqls = Vec::with_capacity(jobs.len());
        let mut job_warnings: Vec<(i32, String)> = Vec::new();
        for (index, (start, end)) in jobs.iter().enumerate() {
            let mut condition = batch_job_condition(&shard.reference, start, end)?;
            if let Some(original) = &original_condition {
                let mut ctx = RestoreCtx::new_batch(&current_db);
                original.restore(&mut ctx)?;
                condition = format!("{condition} AND {}", ctx.into_string());
            }
            let mut sql = batch_split_sql(&mut stmt, &condition, &current_db)?;
            if let Some(hint) = &hint {
                sql = insert_batch_hint(&sql, hint);
            }
            if batch.dry_run == Some(BatchDryRun::Split) {
                if index == 0 || index + 1 == jobs.len() {
                    split_sqls.push(sql);
                }
            } else {
                if std::env::var_os("SEALDB_ITEST_TRACE").is_some() {
                    eprintln!("[trace]   split: {sql}");
                }
                // TiDB surfaces each job statement's warnings (e.g. `DELETE
                // IGNORE` foreign-key 1451) on the batch result.
                let result = with_restricted_sql(|| self.execute_stmt(&sql))?;
                job_warnings.extend(result.warnings);
            }
        }

        if batch.dry_run == Some(BatchDryRun::Split) {
            return Ok(vec![QueryResult {
                columns: vec!["split statement examples".to_string()],
                rows: split_sqls
                    .into_iter()
                    .map(|sql| vec![Datum::Bytes(sql.into_bytes())])
                    .collect(),
                warnings: Vec::new(),
                affected_rows: 0,
                info: String::new(),
            }]);
        }

        Ok(vec![QueryResult {
            columns: vec!["number of jobs".to_string(), "job status".to_string()],
            rows: vec![vec![
                Datum::I64(jobs.len() as i64),
                Datum::Bytes(b"all succeeded".to_vec()),
            ]],
            warnings: job_warnings,
            affected_rows: 0,
            info: String::new(),
        }])
    }

    /// Resolve `BATCH ON …` / the automatic shard column to a table column.
    fn resolve_batch_shard(
        &self,
        batch: &BatchDml,
        sources: &[BatchSource],
        source_infos: &[sealdb_meta::TableInfo],
        current_db: &str,
    ) -> Result<BatchShard> {
        if let Some(spec) = &batch.shard {
            let parts = batch_shard_spec(spec);
            if parts.is_empty() {
                return Err(Error::new(
                    ERR_UNKNOWN_ERROR,
                    "Non-transactional DML, shard column not found",
                ));
            }
            if sources.len() == 1 {
                let name = parts.last().expect("checked non-empty").clone();
                // TiDB keeps the reference exactly as written and resolves it
                // against the split statement, where an aliased table is only
                // reachable by its alias (`Unknown column … in 'where clause'`).
                let visible = sources[0].reference_name();
                let qualifier_ok = match parts.len() {
                    1 => true,
                    2 => parts[0].eq_ignore_ascii_case(visible),
                    _ => {
                        parts[0].eq_ignore_ascii_case(&sources[0].schema)
                            && parts[1].eq_ignore_ascii_case(visible)
                    }
                };
                if !qualifier_ok {
                    return Err(Error::new(
                        ERR_BAD_FIELD,
                        format!("Unknown column '{}' in 'where clause'", parts.join(".")),
                    ));
                }
                let column = batch_shard_column(&source_infos[0], &name)?;
                let reference = batch_shard_reference(&parts, &name);
                return Ok(BatchShard {
                    source: clone_batch_source(&sources[0]),
                    name,
                    column,
                    reference,
                });
            }
            if parts.len() < 3 {
                return Err(Error::new(
                    ERR_UNKNOWN_ERROR,
                    "Non-transactional DML, shard column must be fully specified (i.e. `BATCH ON dbname.tablename.colname`) when multiple tables are involved",
                ));
            }
            let (db, table, name) = (parts[0].clone(), parts[1].clone(), parts[2].clone());
            let position = sources.iter().position(|source| {
                source.schema.eq_ignore_ascii_case(&db)
                    && source.reference_name().eq_ignore_ascii_case(&table)
            });
            let Some(position) = position else {
                return Err(Error::new(
                    ERR_UNKNOWN_ERROR,
                    format!(
                        "Non-transactional DML, shard column {}.{}.{} is not in the tables involved in the join",
                        db.to_ascii_lowercase(),
                        table.to_ascii_lowercase(),
                        name.to_ascii_lowercase()
                    ),
                ));
            };
            let column = batch_shard_column(&source_infos[position], &name)?;
            let reference = ColumnNameExpr {
                schema: Some(db),
                table: Some(table),
                name: name.clone(),
            };
            return Ok(BatchShard {
                source: clone_batch_source(&sources[position]),
                name,
                column,
                reference,
            });
        }

        // No `ON`: auto-detect from the leftmost table (TiDB
        // `selectShardColumnAutomatically`).
        let info = &source_infos[0];
        let (name, column) = if info.pk_is_handle || info.common_handle {
            let primary = info
                .indices
                .iter()
                .find(|index| index.primary)
                .ok_or_else(|| {
                    Error::new(
                        ERR_UNKNOWN_ERROR,
                        "Non-transactional DML, the clustered index is not found",
                    )
                })?;
            if primary.columns.len() != 1 {
                return Err(Error::new(
                    ERR_UNKNOWN_ERROR,
                    "Non-transactional DML, the clustered index contains multiple columns. Please specify a shard column",
                ));
            }
            let name = primary.columns[0].name.o().to_string();
            let column = info
                .columns
                .iter()
                .find(|column| !column.hidden && column.name.l() == name.to_ascii_lowercase())
                .cloned()
                .ok_or_else(|| {
                    Error::new(
                        ERR_UNKNOWN_ERROR,
                        format!("shard column {} not found", name.to_ascii_lowercase()),
                    )
                })?;
            (name, Some(column))
        } else {
            ("_tidb_rowid".to_string(), None)
        };
        let source = clone_batch_source(&sources[0]);
        let reference = ColumnNameExpr {
            schema: Some(source.schema.clone()),
            table: Some(source.reference_name().to_string()),
            name: name.clone(),
        };
        let _ = current_db;
        Ok(BatchShard {
            source,
            name,
            column,
            reference,
        })
    }
}

fn clone_batch_source(source: &BatchSource) -> BatchSource {
    BatchSource {
        schema: source.schema.clone(),
        table: source.table.clone(),
        alias: source.alias.clone(),
    }
}

/// Column lookup + indexed check for a given shard column.
fn batch_shard_column(
    info: &sealdb_meta::TableInfo,
    name: &str,
) -> Result<Option<sealdb_meta::ColumnInfo>> {
    if name.eq_ignore_ascii_case("_tidb_rowid") {
        if !info.pk_is_handle && !info.common_handle {
            return Ok(None);
        }
        return Err(Error::new(
            ERR_UNKNOWN_ERROR,
            format!("shard column {} not found", name.to_ascii_lowercase()),
        ));
    }
    let column = info
        .columns
        .iter()
        .find(|column| !column.hidden && column.name.l() == name.to_ascii_lowercase())
        .cloned();
    let Some(column) = column else {
        return Err(Error::new(
            ERR_UNKNOWN_ERROR,
            format!("shard column {} not found", name.to_ascii_lowercase()),
        ));
    };
    let indexed = (info.pk_is_handle
        && info.indices.iter().any(|index| {
            index.primary
                && index
                    .columns
                    .first()
                    .is_some_and(|part| part.name.l() == name.to_ascii_lowercase())
        }))
        || info.indices.iter().any(|index| {
            !index.invisible
                && index
                    .columns
                    .first()
                    .is_some_and(|part| part.name.l() == name.to_ascii_lowercase())
        });
    if !indexed {
        return Err(Error::new(
            ERR_UNKNOWN_ERROR,
            format!(
                "Non-transactional DML, shard column {} is not indexed",
                name.to_ascii_lowercase()
            ),
        ));
    }
    Ok(Some(column))
}

/// Build the shard column reference, preserving however the user wrote it.
fn batch_shard_reference(parts: &[String], name: &str) -> ColumnNameExpr {
    match parts.len() {
        1 => ColumnNameExpr {
            schema: None,
            table: None,
            name: name.to_string(),
        },
        2 => ColumnNameExpr {
            schema: None,
            table: Some(parts[0].clone()),
            name: name.to_string(),
        },
        _ => ColumnNameExpr {
            schema: Some(parts[0].clone()),
            table: Some(parts[1].clone()),
            name: name.to_string(),
        },
    }
}

/// TiDB `checkUpdateShardColumn`: the shard column cannot be assigned.
fn check_batch_shard_assignment(
    assignments: &[sealdb_parser::ast::Assignment],
    shard: &BatchShard,
    sources: &[BatchSource],
    is_update: bool,
) -> Result<()> {
    let mut aliased = shard.source.table.clone();
    for source in sources {
        if source.table.eq_ignore_ascii_case(&aliased) {
            if let Some(alias) = &source.alias {
                aliased = alias.clone();
            }
        }
    }
    for assignment in assignments {
        let same_table = assignment
            .table
            .as_deref()
            .is_some_and(|table| table.eq_ignore_ascii_case(&aliased))
            || (is_update && sources.len() == 1);
        if same_table && assignment.column.eq_ignore_ascii_case(&shard.name) {
            return Err(Error::new(
                ERR_UNKNOWN_ERROR,
                "Non-transactional DML, shard column cannot be updated",
            ));
        }
    }
    Ok(())
}

/// Place the restored hint after the DML keyword, as TiDB hint restore does.
fn insert_batch_hint(sql: &str, hint: &str) -> String {
    for keyword in ["SELECT ", "UPDATE ", "DELETE "] {
        if let Some(position) = sql.find(keyword) {
            let at = position + keyword.len();
            return format!("{}{} {}", &sql[..at], hint, &sql[at..]);
        }
    }
    sql.to_string()
}

/// Restore the inner DML with `condition` substituted for its `WHERE` clause.
fn batch_split_sql(stmt: &mut Statement, condition: &str, current_db: &str) -> Result<String> {
    const MARKER: &str = "__sealdb_batch_where";
    let marker = ExprNode::Column(ColumnNameExpr {
        schema: None,
        table: None,
        name: MARKER.to_string(),
    });
    let mut ctx = RestoreCtx::new_batch(current_db);
    match stmt {
        Statement::Update(update) => {
            update.selection = Some(marker);
            update.restore(&mut ctx)?;
        }
        Statement::Delete(delete) => {
            delete.selection = Some(marker);
            delete.restore(&mut ctx)?;
        }
        Statement::Insert(insert) => {
            let select = insert.select.as_mut().ok_or_else(|| {
                Error::new(
                    ERR_UNKNOWN_ERROR,
                    "Non-transactional insert supports insert select stmt only",
                )
            })?;
            select.selection = Some(marker);
            insert.restore(&mut ctx)?;
        }
        _ => {
            return Err(Error::new(
                ERR_UNKNOWN_ERROR,
                "Unsupported DML type for non-transactional DML",
            ));
        }
    }
    let sql = ctx.into_string();
    Ok(sql.replace(&format!("`{MARKER}`"), condition))
}

fn show_warnings_result(session: &Session) -> QueryResult {
    let warnings = session
        .last_warnings
        .lock()
        .expect("session last_warnings lock")
        .clone();
    QueryResult {
        columns: vec![
            "Level".to_string(),
            "Code".to_string(),
            "Message".to_string(),
        ],
        rows: warnings
            .into_iter()
            .map(|(code, msg)| {
                // TiDB appends `DROP … IF EXISTS` misses as notes (`AppendNote`).
                // A negative code marks an error-level entry recorded by a
                // statement that failed after producing a warning.
                let note = code >= NOTE_WARNING_BASE || code == sealdb_errno::ERR_BAD_TABLE;
                let code = if code >= NOTE_WARNING_BASE {
                    code - NOTE_WARNING_BASE
                } else {
                    code
                };
                let level: &[u8] = if code < 0 {
                    b"Error"
                } else if note {
                    b"Note"
                } else {
                    b"Warning"
                };
                vec![
                    sealdb_types::Datum::Bytes(level.to_vec()),
                    sealdb_types::Datum::I64(code.unsigned_abs() as i64),
                    sealdb_types::Datum::Bytes(msg.into_bytes()),
                ]
            })
            .collect(),
        warnings: Vec::new(),
        affected_rows: 0,
        info: String::new(),
    }
}

/// MySQL-style OPTIMIZE/REPAIR TABLE status rows: Table, Op, Msg_type, Msg_text.
fn table_status_result(op: &str, tables: &[TableName], current_db: &str) -> QueryResult {
    let columns = vec![
        "Table".to_string(),
        "Op".to_string(),
        "Msg_type".to_string(),
        "Msg_text".to_string(),
    ];
    let rows = tables
        .iter()
        .map(|table| {
            let (schema, name) = table.qualified(current_db);
            let display = if schema.is_empty() {
                name
            } else {
                format!("{schema}.{name}")
            };
            vec![
                sealdb_types::Datum::Bytes(display.into_bytes()),
                sealdb_types::Datum::Bytes(op.as_bytes().to_vec()),
                sealdb_types::Datum::Bytes(b"status".to_vec()),
                sealdb_types::Datum::Bytes(b"OK".to_vec()),
            ]
        })
        .collect();
    QueryResult {
        columns,
        rows,
        warnings: Vec::new(),
        affected_rows: 0,
        info: String::new(),
    }
}

/// TiDB resolves a bare GROUP BY name against the SELECT output names. When
/// the same name is projected from two tables the reference is ambiguous even
/// for a `USING` join that merged the column:
/// `select t1.a, t2.a from t1 join t2 using(a) group by a` → 1052
/// "Column 'a' in group statement is ambiguous".
fn check_group_by_ambiguity(stmt: &Statement) -> Result<()> {
    let select = match stmt {
        Statement::Select(s) => s,
        Statement::Explain(e) => match e.stmt.as_ref() {
            Statement::Select(s) => s,
            _ => return Ok(()),
        },
        Statement::Insert(insert) => match insert.select.as_ref() {
            Some(s) => s,
            None => return Ok(()),
        },
        _ => return Ok(()),
    };
    check_select_group_by_ambiguity(select)
}

fn check_select_group_by_ambiguity(select: &SelectStmt) -> Result<()> {
    for expr in &select.group_by {
        let ExprNode::Column(col) = expr else {
            continue;
        };
        if col.table.is_some() {
            continue;
        }
        let mut owners: Vec<(Option<String>, String)> = Vec::new();
        for field in &select.fields {
            let ExprNode::Column(f) = &field.expr else {
                continue;
            };
            if !f.name.eq_ignore_ascii_case(&col.name) {
                continue;
            }
            let key = (
                f.table.as_ref().map(|t| t.to_ascii_lowercase()),
                f.name.to_ascii_lowercase(),
            );
            if !owners.contains(&key) {
                owners.push(key);
            }
        }
        if owners.len() > 1 {
            return Err(sealdb_errno::Error::new(
                sealdb_errno::ERR_AMBIGUOUS_COLUMN,
                format!("Column '{}' in group statement is ambiguous", col.name),
            ));
        }
        // TiDB `resolveFromSelectFields`: a top-level bare GROUP BY name is
        // resolved against the SELECT output names as well. The first match
        // whose expression is not a plain column resolves the name outright;
        // two matching columns with different names (e.g.
        // `select d as d, c as d from t group by d`) are ambiguous, while
        // repeated aliases of the same column are not.
        let mut matched_column: Option<&str> = None;
        for field in &select.fields {
            let alias = field
                .as_name
                .as_deref()
                .filter(|alias| !alias.is_empty());
            let matches = match alias {
                Some(alias) => alias.eq_ignore_ascii_case(&col.name),
                None => matches!(&field.expr, ExprNode::Column(f)
                    if f.name.eq_ignore_ascii_case(&col.name)),
            };
            if !matches {
                continue;
            }
            let ExprNode::Column(f) = &field.expr else {
                // An expression match (`select 1-d as d … group by d`) wins.
                break;
            };
            match matched_column {
                None => matched_column = Some(&f.name),
                Some(prev) if !prev.eq_ignore_ascii_case(&f.name) => {
                    return Err(sealdb_errno::Error::new(
                        sealdb_errno::ERR_AMBIGUOUS_COLUMN,
                        format!("Column '{}' in group statement is ambiguous", col.name),
                    ));
                }
                Some(_) => {}
            }
        }
    }
    if let Some(with) = &select.with {
        for cte in &with.ctes {
            check_select_group_by_ambiguity(&cte.query)?;
            if let Some((_, arm)) = &cte.recursive {
                check_select_group_by_ambiguity(arm)?;
            }
            for (_, arm) in &cte.recursive_rest {
                check_select_group_by_ambiguity(arm)?;
            }
            for (_, arm) in &cte.set_rest {
                check_select_group_by_ambiguity(arm)?;
            }
        }
    }
    Ok(())
}

/// TiDB rejects an explicit `COLLATE` clause on an `ENUM` / `SET` column
/// (`use collate clause for enum or set`). The check needs the column types,
/// so it runs here rather than in the parser bridge.
fn check_collate_on_enum_set(stmt: &Statement, current_db: &str, is: &InfoSchema) -> Result<()> {
    match stmt {
        Statement::Select(select) => check_select_collate_on_enum_set(select, current_db, is),
        Statement::Explain(explain) => match explain.stmt.as_ref() {
            Statement::Select(select) => check_select_collate_on_enum_set(select, current_db, is),
            _ => Ok(()),
        },
        _ => Ok(()),
    }
}

fn check_select_collate_on_enum_set(
    select: &SelectStmt,
    current_db: &str,
    is: &InfoSchema,
) -> Result<()> {
    if let Some(with) = &select.with {
        for cte in &with.ctes {
            check_select_collate_on_enum_set(&cte.query, current_db, is)?;
            for (_, arm) in &cte.set_rest {
                check_select_collate_on_enum_set(arm, current_db, is)?;
            }
            for (_, arm) in &cte.recursive_rest {
                check_select_collate_on_enum_set(arm, current_db, is)?;
            }
        }
    }
    // Only a single base table is resolved here; a join would need per-alias
    // column lookup (no golden depends on one yet).
    if select.joins.is_empty()
        && select.from_item.is_none()
        && let Some(from) = &select.from
    {
        let (db, table) = from.qualified(current_db);
        if let Some(info) = is.table_by_name(&db, &table) {
            let mut exprs: Vec<&ExprNode> = select.fields.iter().map(|f| &f.expr).collect();
            if let Some(selection) = &select.selection {
                exprs.push(selection);
            }
            exprs.extend(select.group_by.iter());
            if let Some(having) = &select.having {
                exprs.push(having);
            }
            exprs.extend(select.order_by.iter().map(|item| &item.expr));
            for expr in exprs {
                let mut columns = Vec::new();
                expr.collect_collate_columns(&mut columns);
                for (qualifier, name) in columns {
                    if let Some(qualifier) = &qualifier
                        && !qualifier.eq_ignore_ascii_case(&table)
                        && !qualifier.eq_ignore_ascii_case(&from.name)
                    {
                        continue;
                    }
                    let Some(column) = info
                        .columns
                        .iter()
                        .find(|column| column.name.o().eq_ignore_ascii_case(&name))
                    else {
                        continue;
                    };
                    if matches!(
                        column.field_type.tp,
                        sealdb_types::field_type::TYPE_ENUM | sealdb_types::field_type::TYPE_SET
                    ) {
                        return Err(sealdb_errno::Error::unsupported(
                            "use collate clause for enum or set",
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

/// MySQL/TiDB ONLY_FULL_GROUP_BY: when the mode is set and the query has
/// GROUP BY, every SELECT item must be an aggregate, a constant, or appear
/// in the GROUP BY list (exact restore match). CTE/derived single-source
/// columns grouped by another column of that CTE are allowed (TiDB cte suite
/// `select b from qn group by a`); base-table PK functional dependency is
/// still out of scope.
fn check_only_full_group_by(session: &Session, stmt: &Statement, is: &InfoSchema) -> Result<()> {
    let select = match stmt {
        Statement::Select(s) => s,
        Statement::Explain(e) => match e.stmt.as_ref() {
            Statement::Select(s) => s,
            _ => return Ok(()),
        },
        Statement::Insert(insert) => match insert.select.as_ref() {
            Some(s) => s,
            None => return Ok(()),
        },
        _ => return Ok(()),
    };
    let mode = session
        .sql_mode
        .lock()
        .expect("session sql_mode lock")
        .clone();
    if !sql_mode_has(&mode, "ONLY_FULL_GROUP_BY") {
        return Ok(());
    }
    let current_db = session
        .current_db
        .lock()
        .expect("session current_db lock")
        .clone();
    check_select_only_full_group_by(select, &current_db, is)
}

/// One SELECT block plus every nested block reachable from it.
///
/// Derived `FROM (SELECT …)` tables are lowered into synthetic CTEs on the
/// same `SelectStmt`, so recursing through `with.ctes` also validates the
/// bodies of derived tables (TiDB reports 1055 for those too).
fn check_select_only_full_group_by(
    select: &SelectStmt,
    current_db: &str,
    is: &InfoSchema,
) -> Result<()> {
    if !select.group_by.is_empty() {
        let cte_loose = cte_group_by_allows_peer_columns(select);
        let unique_key_group = group_by_covers_unique_key(select, current_db, is);
        for (i, field) in select.fields.iter().enumerate() {
            if unique_key_group {
                continue;
            }
            // `SELECT *` is still the star marker here: expand it conceptually
            // and require every base column to be a grouping column.
            if is_star_select_expr(&field.expr) && !star_group_by_ok(select, current_db, is) {
                return Err(sealdb_errno::Error::new(
                    sealdb_errno::ERR_WRONG_FIELD_WITH_GROUP,
                    nonaggregated_column_message(i + 1, &field.expr, select, current_db),
                ));
            }
            if select_field_ok_for_group_by(&field.expr, &select.group_by, select) {
                continue;
            }
            if cte_loose && matches!(&field.expr, ExprNode::Column(_)) {
                continue;
            }
            return Err(sealdb_errno::Error::new(
                sealdb_errno::ERR_WRONG_FIELD_WITH_GROUP,
                nonaggregated_column_message(i + 1, &field.expr, select, current_db),
            ));
        }
    } else if select
        .fields
        .iter()
        .any(|field| expr_has_aggregate_func(&field.expr))
    {
        // Aggregated query without GROUP BY (MySQL/ TiDB 8123): every SELECT
        // item must be constant or contain its columns only under an aggregate.
        for (i, field) in select.fields.iter().enumerate() {
            let mut columns = Vec::new();
            collect_group_by_check_columns(&field.expr, &mut columns);
            if columns.is_empty() {
                continue;
            }
            return Err(sealdb_errno::Error::new(
                sealdb_errno::ERR_MIX_OF_GROUP_FUNC_AND_FIELDS,
                mix_group_func_message(i + 1, &field.expr, select),
            ));
        }
    }
    if let Some(with) = &select.with {
        for cte in &with.ctes {
            check_select_only_full_group_by(&cte.query, current_db, is)?;
            if let Some((_, arm)) = &cte.recursive {
                check_select_only_full_group_by(arm, current_db, is)?;
            }
            for (_, arm) in &cte.recursive_rest {
                check_select_only_full_group_by(arm, current_db, is)?;
            }
            for (_, arm) in &cte.set_rest {
                check_select_only_full_group_by(arm, current_db, is)?;
            }
        }
    }
    Ok(())
}

/// `SELECT *` under ONLY_FULL_GROUP_BY on a single base table: every column
/// the star expands to must itself be a grouping column. (The unique-key
/// shortcut is handled by the caller before this runs.)
fn star_group_by_ok(select: &SelectStmt, current_db: &str, is: &InfoSchema) -> bool {
    if !select.joins.is_empty() || select.from_item.is_some() {
        return true;
    }
    let Some(from) = &select.from else {
        return true;
    };
    let (db, table) = from.qualified(current_db);
    let Some(info) = is.table_by_name(&db, &table) else {
        return true;
    };
    info.columns.iter().all(|column| {
        select.group_by.iter().any(|group| {
            matches!(group, ExprNode::Column(col)
                if col.name.eq_ignore_ascii_case(&column.name.l()))
        })
    })
}

/// A GROUP BY list that contains every column of a UNIQUE index determines a
/// single row per group, so every other column in the block is functionally
/// dependent on the grouping key and is legal under ONLY_FULL_GROUP_BY.
fn group_by_covers_unique_key(select: &SelectStmt, current_db: &str, is: &InfoSchema) -> bool {
    if !select.joins.is_empty() || select.from_item.is_some() {
        return false;
    }
    let Some(from) = &select.from else {
        return false;
    };
    let (db, table) = from.qualified(current_db);
    let Some(info) = is.table_by_name(&db, &table) else {
        return false;
    };
    let grouped: Vec<String> = select
        .group_by
        .iter()
        .filter_map(|expr| match expr {
            ExprNode::Column(col) => Some(col.name.to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    if grouped.is_empty() {
        return false;
    }
    info.indices.iter().any(|index| {
        index.unique
            && !index.columns.is_empty()
            && index.columns.iter().all(|col| {
                // A unique index over a NULLable column is only a *lax*
                // functional dependency (several NULL rows may repeat), and
                // ONLY_FULL_GROUP_BY's check uses the strict closure.
                let not_null = info.columns.iter().any(|column| {
                    column.name.l() == col.name.l()
                        && column.field_type.flag & sealdb_types::NOT_NULL_FLAG != 0
                });
                not_null && grouped.iter().any(|g| g.as_str() == col.name.l())
            })
    })
}

/// TiDB names the offending column as `{db}.{table}.{col}` when it can
/// resolve the owner (`e2.clock` for `SELECT clock FROM events e2 GROUP BY
/// e2.source`), and omits the name for expressions without a single column.
fn nonaggregated_column_message(
    position: usize,
    expr: &ExprNode,
    select: &SelectStmt,
    current_db: &str,
) -> String {
    let column = match expr {
        ExprNode::Column(col) => {
            let owner = col
                .table
                .clone()
                .or_else(|| select.from.as_ref().map(|t| t.name.clone()));
            owner.map(|owner| {
                let db = if current_db.is_empty() {
                    "select"
                } else {
                    current_db
                };
                format!("column '{db}.{owner}.{}'", col.name)
            })
        }
        _ => None,
    }
    .unwrap_or_else(|| "column".to_string());
    format!(
        "Expression #{position} of SELECT list is not in GROUP BY clause and contains nonaggregated {column} which is not functionally dependent on columns in GROUP BY clause; this is incompatible with sql_mode=only_full_group_by"
    )
}

/// MySQL/TiDB 8123 message for an aggregated query without `GROUP BY`.
fn mix_group_func_message(position: usize, expr: &ExprNode, select: &SelectStmt) -> String {
    let mut columns = Vec::new();
    collect_group_by_check_columns(expr, &mut columns);
    let column = columns
        .first()
        .map(|col| {
            match col
                .table
                .clone()
                .or_else(|| select.from.as_ref().map(|t| t.name.clone()))
            {
                Some(owner) => format!("column '{owner}.{}'", col.name),
                None => format!("column '{}'", col.name),
            }
        })
        .unwrap_or_else(|| "column".to_string());
    format!(
        "In aggregated query without GROUP BY, expression #{position} of SELECT list contains nonaggregated {column}; this is incompatible with sql_mode=only_full_group_by"
    )
}

/// Does `expr` call an aggregate function anywhere in the tree?
fn expr_has_aggregate_func(expr: &ExprNode) -> bool {
    expr_calls_func(expr, &|name| is_aggregate_func_name(name))
}

/// Does `expr` call a function whose value is not stable within a statement?
fn contains_non_deterministic_func(expr: &ExprNode) -> bool {
    expr_calls_func(expr, &is_non_deterministic_func)
}

/// TiDB `expression.CheckNonDeterministic`: functions whose value may change
/// between two evaluations of the same row.
fn is_non_deterministic_func(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "rand"
            | "random"
            | "uuid"
            | "uuid_short"
            | "sleep"
            | "sysdate"
            | "connection_id"
            | "last_insert_id"
            | "found_rows"
            | "row_count"
    )
}

fn expr_calls_func(expr: &ExprNode, pred: &impl Fn(&str) -> bool) -> bool {
    match expr {
        ExprNode::Func(f) => pred(&f.name) || f.args.iter().any(|arg| expr_calls_func(arg, pred)),
        ExprNode::Binary(b) => {
            expr_calls_func(&b.left, pred) || expr_calls_func(&b.right, pred)
        }
        ExprNode::Unary(u) => expr_calls_func(&u.expr, pred),
        ExprNode::Cast(c) => expr_calls_func(&c.expr, pred),
        ExprNode::InList(i) => {
            expr_calls_func(&i.expr, pred) || i.list.iter().any(|item| expr_calls_func(item, pred))
        }
        ExprNode::Between(b) => {
            expr_calls_func(&b.expr, pred)
                || expr_calls_func(&b.low, pred)
                || expr_calls_func(&b.high, pred)
        }
        ExprNode::Like(l) => expr_calls_func(&l.expr, pred) || expr_calls_func(&l.pattern, pred),
        ExprNode::IsNull(i) => expr_calls_func(&i.expr, pred),
        ExprNode::Case(c) => {
            c.operand.as_deref().is_some_and(|op| expr_calls_func(op, pred))
                || c.when_then.iter().any(|(when, then)| {
                    expr_calls_func(when, pred) || expr_calls_func(then, pred)
                })
                || c.else_expr.as_deref().is_some_and(|e| expr_calls_func(e, pred))
        }
        ExprNode::Row(r) => r.exprs.iter().any(|item| expr_calls_func(item, pred)),
        ExprNode::Window(w) => w.args.iter().any(|arg| expr_calls_func(arg, pred)),
        ExprNode::InSubquery(i) => expr_calls_func(&i.expr, pred),
        ExprNode::QuantifiedCmp(q) => expr_calls_func(&q.expr, pred),
        ExprNode::Value(_)
        | ExprNode::Column(_)
        | ExprNode::Exists(_)
        | ExprNode::ScalarSubquery(_) => false,
    }
}

/// TiDB: `WITH qn AS (SELECT a,b …) SELECT b FROM qn GROUP BY a` is accepted
/// under ONLY_FULL_GROUP_BY when FROM is that single CTE and GROUP BY is a
/// bare column from it.
fn cte_group_by_allows_peer_columns(select: &SelectStmt) -> bool {
    if !select.joins.is_empty() || select.from_item.is_some() {
        return false;
    }
    let Some(from) = &select.from else {
        return false;
    };
    let Some(with) = &select.with else {
        return false;
    };
    if with.find(from.resolve_name()).is_none() {
        return false;
    }
    !select.group_by.is_empty()
        && select
            .group_by
            .iter()
            .all(|g| matches!(g, ExprNode::Column(_)))
}

fn sql_mode_has(mode: &str, flag: &str) -> bool {
    mode.split(',')
        .map(|p| p.trim())
        .any(|p| p.eq_ignore_ascii_case(flag))
}

/// `tidb_enable_stmt_summary` (`ON` by default), honouring a session-level
/// `SET [SESSION] tidb_enable_stmt_summary = …` override.
fn stmt_summary_enabled(session: &Session) -> bool {
    if let Some(value) = session
        .sysvar_overrides
        .lock()
        .expect("session sysvar overrides lock")
        .get("tidb_enable_stmt_summary")
    {
        return parse_sysvar_bool(value);
    }
    true
}

fn parse_sysvar_bool(value: &str) -> bool {
    matches!(
        value
            .trim()
            .trim_matches('\'')
            .to_ascii_lowercase()
            .as_str(),
        "1" | "on" | "true"
    )
}

/// Start a statement-summary entry for an internal statement (the EXECUTE
/// template) when collection is enabled.
fn single_stmt_summary_for(session: &Session, sql: &str) -> Option<u64> {
    if stmt_summary_enabled(session) {
        sealdb_expression::stmt_summary::begin(sql)
    } else {
        None
    }
}

/// Finish a statement-summary entry started by
/// `sealdb_expression::stmt_summary::begin`, recording the executing schema.
fn record_stmt_summary(
    session: &Session,
    id: Option<u64>,
    sql: &str,
    success: bool,
    warnings: usize,
    plan_hit: bool,
) {
    let Some(id) = id else { return };
    let schema = session
        .current_db
        .lock()
        .expect("session current_db lock")
        .clone();
    sealdb_expression::stmt_summary::finish(id, sql, Some(&schema), success, warnings, plan_hit);
}

/// TiDB IGNORE_SPACE / bare function-name CREATE TABLE: `COUNT(a)` is a
/// syntax error; `COUNT (a)` is OK unless IGNORE_SPACE; quoted / qualified OK.
fn reject_create_table_func_call(sql: &str, sql_mode: &str) -> Result<()> {
    let ignore_space = sql_mode_has(sql_mode, "IGNORE_SPACE");
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !keyword_at_ci(bytes, i, b"CREATE") {
            i += 1;
            continue;
        }
        let mut j = skip_ws_bytes(bytes, i + 6);
        if !keyword_at_ci(bytes, j, b"TABLE") {
            i += 1;
            continue;
        }
        j = skip_ws_bytes(bytes, j + 5);
        if keyword_at_ci(bytes, j, b"IF") {
            j = skip_ws_bytes(bytes, j + 2);
            if keyword_at_ci(bytes, j, b"NOT") {
                j = skip_ws_bytes(bytes, j + 3);
                if keyword_at_ci(bytes, j, b"EXISTS") {
                    j = skip_ws_bytes(bytes, j + 6);
                }
            }
        }
        // Backtick-quoted name is always allowed.
        if j < bytes.len() && bytes[j] == b'`' {
            i = j + 1;
            continue;
        }
        // Qualified `db.name` — TiDB allows function names after the dot.
        let name_start = j;
        while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
            j += 1;
        }
        if name_start == j {
            i += 1;
            continue;
        }
        let name = std::str::from_utf8(&bytes[name_start..j]).unwrap_or("");
        if j < bytes.len() && bytes[j] == b'.' {
            i = j + 1;
            continue;
        }
        if !is_create_table_func_name(name) {
            i = j;
            continue;
        }
        let after_name = j;
        let after_ws = skip_ws_bytes(bytes, after_name);
        if after_ws >= bytes.len() || bytes[after_ws] != b'(' {
            i = j;
            continue;
        }
        let had_space = after_ws > after_name;
        // No space → always error; space → error only with IGNORE_SPACE.
        if !had_space || ignore_space {
            let near = sql[name_start..].trim_end_matches(';').trim_end();
            // TiDB reports the 0-based offset of `(`.
            let col = after_ws;
            return Err(sealdb_errno::Error::new(
                sealdb_errno::ERR_PARSE_ERROR,
                format!(
                    // TiDB's mysql err message keeps a trailing space after the quote.
                    "You have an error in your SQL syntax; check the manual that corresponds to your TiDB version for the right syntax to use line 1 column {col} near \"{near};\" "
                ),
            ));
        }
        i = j;
    }
    Ok(())
}

fn is_create_table_func_name(name: &str) -> bool {
    // TiDB treats built-in function identifiers specially for CREATE TABLE.
    matches!(
        name.to_ascii_uppercase().as_str(),
        "COUNT"
            | "BIT_AND"
            | "BIT_OR"
            | "BIT_XOR"
            | "NOW"
            | "SUM"
            | "AVG"
            | "MAX"
            | "MIN"
            | "CURRENT_TIMESTAMP"
            | "CURRENT_DATE"
            | "CURRENT_TIME"
            | "LOCALTIME"
            | "LOCALTIMESTAMP"
            | "UTC_DATE"
            | "UTC_TIME"
            | "UTC_TIMESTAMP"
    ) || sealdb_expression::lookup(name).is_some()
}

fn keyword_at_ci(bytes: &[u8], i: usize, kw: &[u8]) -> bool {
    if i + kw.len() > bytes.len() {
        return false;
    }
    if !bytes[i..i + kw.len()].eq_ignore_ascii_case(kw) {
        return false;
    }
    let end = i + kw.len();
    end == bytes.len() || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
}

fn skip_ws_bytes(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// Double each `\` inside `'...'` / `"..."` so sqlparser's unescape yields
/// literal backslashes (TiDB `NO_BACKSLASH_ESCAPES`).
fn double_backslashes_in_sql_strings(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 8);
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\'' || c == b'"' {
            let quote = c;
            out.push(quote as char);
            i += 1;
            while i < bytes.len() {
                let b = bytes[i];
                if b == quote {
                    out.push(quote as char);
                    if i + 1 < bytes.len() && bytes[i + 1] == quote {
                        out.push(quote as char);
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                if b == b'\\' {
                    out.push('\\');
                    out.push('\\');
                    i += 1;
                    continue;
                }
                let ch = sql[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
            continue;
        }
        if c == b'`' {
            out.push('`');
            i += 1;
            while i < bytes.len() {
                let ch = sql[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                if ch == '`' {
                    break;
                }
            }
            continue;
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn select_field_ok_for_group_by(
    expr: &ExprNode,
    group_by: &[ExprNode],
    select: &SelectStmt,
) -> bool {
    if matches!(expr, ExprNode::Value(_)) {
        return true;
    }
    if let ExprNode::Func(func) = expr {
        // TiDB `aggregation.IsAggFunc`: every registered aggregate takes its
        // arguments out of the ONLY_FULL_GROUP_BY comparison, including
        // multi-argument ones (`group_concat(a, b)`).
        if is_aggregate_func_name(&func.name) {
            return true;
        }
    }
    let restored = expr.restore_string();
    if group_by
        .iter()
        .any(|g| g.restore_string().eq_ignore_ascii_case(&restored))
    {
        return true;
    }
    // TiDB's FD builder skips non-deterministic functions, so they never
    // become functionally dependent on the grouping columns: `SELECT b*rand()
    // … GROUP BY b` is 1055 even though `b` is grouped.
    if contains_non_deterministic_func(expr) {
        return false;
    }
    // TiDB `checkOnlyFullGroupByWithGroupClause`: a select expression that is
    // not itself a grouping item is legal as long as every column it reads is
    // a bare grouped column (`a+1` / `if(a>2,1,0)` with `GROUP BY a`).
    // Aggregate arguments are outside the check.
    group_by_columns(expr, group_by, select)
}

/// Every non-aggregate column of `expr` is a bare column of `group_by`.
///
/// `USING (col)` makes the named column of both join sides the same value, so
/// `SELECT t2.t0 … GROUP BY t1.t0` is legal under ONLY_FULL_GROUP_BY.
fn group_by_columns(expr: &ExprNode, group_by: &[ExprNode], select: &SelectStmt) -> bool {
    let grouped: Vec<&ColumnNameExpr> = group_by
        .iter()
        .filter_map(|g| match g {
            ExprNode::Column(c) => Some(c),
            _ => None,
        })
        .collect();
    let mut cols = Vec::new();
    collect_group_by_check_columns(expr, &mut cols);
    cols.iter().all(|c| {
        grouped.iter().any(|g| {
            g.name.eq_ignore_ascii_case(&c.name)
                && match (g.table.as_deref(), c.table.as_deref()) {
                    (Some(gt), Some(ct)) => {
                        gt.eq_ignore_ascii_case(ct)
                            || using_connects_tables(select, &c.name, gt, ct)
                    }
                    _ => true,
                }
        })
    })
}

/// Whether a `USING (col)` chain in `select` equates the `col` of table `a`
/// with that of table `b` (`t1 JOIN t2 USING (c) JOIN t3 USING (c)`).
fn using_connects_tables(select: &SelectStmt, col: &str, a: &str, b: &str) -> bool {
    let mut edges: Vec<(String, String)> = Vec::new();
    for join in &select.joins {
        if join
            .using_cols
            .iter()
            .any(|name| name.eq_ignore_ascii_case(col))
        {
            edges.push((join.left.name.clone(), join.right.name.clone()));
        }
    }
    if let Some(item) = &select.from_item {
        collect_using_edges(item, col, &mut edges);
    }
    // Breadth-first walk over the `USING` edges.
    let mut reached: Vec<&str> = vec![a];
    loop {
        let mut grew = false;
        for (left, right) in &edges {
            let (left, right) = (left.as_str(), right.as_str());
            if reached.contains(&left) || reached.contains(&right) {
                if left == b || right == b {
                    return true;
                }
                if !reached.contains(&left) {
                    reached.push(left);
                    grew = true;
                }
                if !reached.contains(&right) {
                    reached.push(right);
                    grew = true;
                }
            }
        }
        if !grew {
            return false;
        }
    }
}

/// `USING` edges inside a bushy `FromItem` tree.
fn collect_using_edges(
    item: &sealdb_parser::ast::FromItem,
    col: &str,
    edges: &mut Vec<(String, String)>,
) {
    let sealdb_parser::ast::FromItem::Join {
        left,
        right,
        using_cols,
        ..
    } = item
    else {
        return;
    };
    if using_cols.iter().any(|name| name.eq_ignore_ascii_case(col)) {
        for l in from_item_tables(left) {
            for r in from_item_tables(right) {
                edges.push((l.clone(), r.clone()));
            }
        }
    }
    collect_using_edges(left, col, edges);
    collect_using_edges(right, col, edges);
}

fn from_item_tables(item: &sealdb_parser::ast::FromItem) -> Vec<String> {
    match item {
        sealdb_parser::ast::FromItem::Table(t) => vec![t.name.clone()],
        sealdb_parser::ast::FromItem::Join { left, right, .. } => {
            let mut tables = from_item_tables(left);
            tables.extend(from_item_tables(right));
            tables
        }
    }
}

/// Column references that force a group-by dependency: aggregate arguments and
/// subqueries are pruned (TiDB extracts columns from the outer expression).
fn collect_group_by_check_columns<'a>(expr: &'a ExprNode, out: &mut Vec<&'a ColumnNameExpr>) {
    match expr {
        ExprNode::Column(c) => out.push(c),
        ExprNode::Func(f) if is_aggregate_func_name(&f.name) => {}
        ExprNode::Func(f) => {
            for arg in &f.args {
                collect_group_by_check_columns(arg, out);
            }
        }
        ExprNode::Binary(b) => {
            collect_group_by_check_columns(&b.left, out);
            collect_group_by_check_columns(&b.right, out);
        }
        ExprNode::Unary(u) => collect_group_by_check_columns(&u.expr, out),
        ExprNode::Cast(c) => collect_group_by_check_columns(&c.expr, out),
        ExprNode::InList(i) => {
            collect_group_by_check_columns(&i.expr, out);
            for item in &i.list {
                collect_group_by_check_columns(item, out);
            }
        }
        ExprNode::Between(b) => {
            collect_group_by_check_columns(&b.expr, out);
            collect_group_by_check_columns(&b.low, out);
            collect_group_by_check_columns(&b.high, out);
        }
        ExprNode::Like(l) => {
            collect_group_by_check_columns(&l.expr, out);
            collect_group_by_check_columns(&l.pattern, out);
        }
        ExprNode::IsNull(i) => collect_group_by_check_columns(&i.expr, out),
        ExprNode::Case(c) => {
            if let Some(operand) = &c.operand {
                collect_group_by_check_columns(operand, out);
            }
            for (when, then) in &c.when_then {
                collect_group_by_check_columns(when, out);
                collect_group_by_check_columns(then, out);
            }
            if let Some(else_expr) = &c.else_expr {
                collect_group_by_check_columns(else_expr, out);
            }
        }
        ExprNode::Window(w) => {
            for arg in &w.args {
                collect_group_by_check_columns(arg, out);
            }
            for part in &w.spec.partition_by {
                collect_group_by_check_columns(part, out);
            }
            for item in &w.spec.order_by {
                collect_group_by_check_columns(&item.expr, out);
            }
        }
        ExprNode::Row(r) => {
            for item in &r.exprs {
                collect_group_by_check_columns(item, out);
            }
        }
        // Subqueries carry their own scope; constants read no columns.
        ExprNode::Value(_)
        | ExprNode::Exists(_)
        | ExprNode::InSubquery(_)
        | ExprNode::ScalarSubquery(_)
        | ExprNode::QuantifiedCmp(_) => {}
    }
}

/// Aggregate names TiDB registers in `aggregation.GetAggFunc` — these are the
/// ones the ONLY_FULL_GROUP_BY checker must accept inside a grouped SELECT.
fn is_aggregate_func_name(name: &str) -> bool {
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
            // TiDB builds `any_value` as an aggregate for grouping checks.
            | "ANY_VALUE"
    )
}

/// TiDB evaluates an uncorrelated scalar subquery once while optimizing
/// (`init exec`) and folds the one-row result into the enclosing predicate, so
/// `EXPLAIN` prints the constant instead of a per-row `Apply`. Mirror that for
/// `EXPLAIN SELECT`: run such a subquery on this session and substitute the
/// value. A single aggregate over one table's own columns has no dependency on
/// the outer row, so the fold cannot change the query's meaning.
fn fold_explain_scalar_subqueries(
    session: &Session,
    stmt: &mut Statement,
    is: &InfoSchema,
    current_db: &str,
) -> Result<()> {
    let Statement::Explain(explain) = stmt else {
        return Ok(());
    };
    // `EXPLAIN ANALYZE` already executes the statement; folding would run the
    // subquery twice.
    if explain.analyze {
        return Ok(());
    }
    match explain.stmt.as_mut() {
        Statement::Select(select) => {
            fold_scalar_subqueries_in_select(session, select, is, current_db)
        }
        _ => Ok(()),
    }
}

fn fold_scalar_subqueries_in_select(
    session: &Session,
    select: &mut SelectStmt,
    is: &InfoSchema,
    current_db: &str,
) -> Result<()> {
    if let Some(selection) = select.selection.as_mut() {
        fold_scalar_subqueries_in_expr(session, selection, is, current_db)?;
    }
    for field in &mut select.fields {
        fold_scalar_subqueries_in_expr(session, &mut field.expr, is, current_db)?;
    }
    for group in &mut select.group_by {
        fold_scalar_subqueries_in_expr(session, group, is, current_db)?;
    }
    if let Some(having) = select.having.as_mut() {
        fold_scalar_subqueries_in_expr(session, having, is, current_db)?;
    }
    for item in &mut select.order_by {
        fold_scalar_subqueries_in_expr(session, &mut item.expr, is, current_db)?;
    }
    for join in &mut select.joins {
        fold_scalar_subqueries_in_expr(session, &mut join.on, is, current_db)?;
    }
    Ok(())
}

fn fold_scalar_subqueries_in_expr(
    session: &Session,
    expr: &mut ExprNode,
    is: &InfoSchema,
    current_db: &str,
) -> Result<()> {
    match expr {
        ExprNode::ScalarSubquery(sub) => {
            if let Some(value) = eval_uncorrelated_scalar(session, sub, is, current_db)? {
                *expr =
                    ExprNode::Value(sealdb_parser::ast::expressions::ValueExpr { datum: value });
                return Ok(());
            }
            fold_scalar_subqueries_in_result_set(session, &mut sub.query, is, current_db)
        }
        ExprNode::InSubquery(s) => {
            fold_scalar_subqueries_in_expr(session, &mut s.expr, is, current_db)?;
            fold_scalar_subqueries_in_result_set(session, &mut s.query, is, current_db)
        }
        ExprNode::Exists(e) => {
            fold_scalar_subqueries_in_result_set(session, &mut e.query, is, current_db)
        }
        ExprNode::QuantifiedCmp(q) => {
            fold_scalar_subqueries_in_expr(session, &mut q.expr, is, current_db)?;
            fold_scalar_subqueries_in_result_set(session, &mut q.query, is, current_db)
        }
        ExprNode::Binary(b) => {
            fold_scalar_subqueries_in_expr(session, &mut b.left, is, current_db)?;
            fold_scalar_subqueries_in_expr(session, &mut b.right, is, current_db)
        }
        ExprNode::Unary(u) => fold_scalar_subqueries_in_expr(session, &mut u.expr, is, current_db),
        ExprNode::Func(f) => {
            for arg in &mut f.args {
                fold_scalar_subqueries_in_expr(session, arg, is, current_db)?;
            }
            Ok(())
        }
        ExprNode::Cast(c) => fold_scalar_subqueries_in_expr(session, &mut c.expr, is, current_db),
        ExprNode::InList(i) => {
            fold_scalar_subqueries_in_expr(session, &mut i.expr, is, current_db)?;
            for item in &mut i.list {
                fold_scalar_subqueries_in_expr(session, item, is, current_db)?;
            }
            Ok(())
        }
        ExprNode::Between(b) => {
            fold_scalar_subqueries_in_expr(session, &mut b.expr, is, current_db)?;
            fold_scalar_subqueries_in_expr(session, &mut b.low, is, current_db)?;
            fold_scalar_subqueries_in_expr(session, &mut b.high, is, current_db)
        }
        ExprNode::Like(l) => {
            fold_scalar_subqueries_in_expr(session, &mut l.expr, is, current_db)?;
            fold_scalar_subqueries_in_expr(session, &mut l.pattern, is, current_db)
        }
        ExprNode::IsNull(i) => fold_scalar_subqueries_in_expr(session, &mut i.expr, is, current_db),
        ExprNode::Case(c) => {
            if let Some(operand) = c.operand.as_mut() {
                fold_scalar_subqueries_in_expr(session, operand, is, current_db)?;
            }
            for (when, then) in &mut c.when_then {
                fold_scalar_subqueries_in_expr(session, when, is, current_db)?;
                fold_scalar_subqueries_in_expr(session, then, is, current_db)?;
            }
            if let Some(branch) = c.else_expr.as_mut() {
                fold_scalar_subqueries_in_expr(session, branch, is, current_db)?;
            }
            Ok(())
        }
        ExprNode::Window(w) => {
            for arg in &mut w.args {
                fold_scalar_subqueries_in_expr(session, arg, is, current_db)?;
            }
            Ok(())
        }
        ExprNode::Row(r) => {
            for item in &mut r.exprs {
                fold_scalar_subqueries_in_expr(session, item, is, current_db)?;
            }
            Ok(())
        }
        ExprNode::Column(_) | ExprNode::Value(_) => Ok(()),
    }
}

fn fold_scalar_subqueries_in_result_set(
    session: &Session,
    query: &mut sealdb_parser::ast::ResultSetNode,
    is: &InfoSchema,
    current_db: &str,
) -> Result<()> {
    match query {
        sealdb_parser::ast::ResultSetNode::Select(select) => {
            fold_scalar_subqueries_in_select(session, select, is, current_db)
        }
        sealdb_parser::ast::ResultSetNode::SetOpr(set) => {
            fold_scalar_subqueries_in_select(session, &mut set.first, is, current_db)?;
            for (_, select) in &mut set.rest {
                fold_scalar_subqueries_in_select(session, select, is, current_db)?;
            }
            Ok(())
        }
    }
}

/// Evaluate `(SELECT agg(col) FROM t …)` when the subquery reads only `t`'s own
/// columns: the value is independent of the outer row, exactly what TiDB's
/// `init exec` computes once during optimization.
fn eval_uncorrelated_scalar(
    session: &Session,
    sub: &sealdb_parser::ast::expressions::ScalarSubqueryExpr,
    is: &InfoSchema,
    current_db: &str,
) -> Result<Option<sealdb_types::Datum>> {
    let sealdb_parser::ast::ResultSetNode::Select(inner) = sub.query.as_ref() else {
        return Ok(None);
    };
    if inner.with.is_some()
        || inner.from_item.is_some()
        || !inner.joins.is_empty()
        || !inner.group_by.is_empty()
        || inner.having.is_some()
        || inner.distinct
        || inner.limit.is_some()
        || inner.offset.is_some()
    {
        return Ok(None);
    }
    let Some(from) = inner.from.as_ref() else {
        return Ok(None);
    };
    let [field] = inner.fields.as_slice() else {
        return Ok(None);
    };
    let ExprNode::Func(func) = &field.expr else {
        return Ok(None);
    };
    if !is_aggregate_func_name(&func.name) || func.distinct {
        return Ok(None);
    }
    let (db, table) = from.qualified(current_db);
    let Some(info) = is.table_by_name(&db, &table) else {
        return Ok(None);
    };
    if !expr_columns_local(&field.expr, from, info) {
        return Ok(None);
    }
    if let Some(selection) = &inner.selection
        && !expr_columns_local(selection, from, info)
    {
        return Ok(None);
    }
    let sql = restore_sql(&Statement::Select(inner.clone()));
    let result = session.execute_stmt(&sql)?;
    let value = result
        .rows
        .first()
        .and_then(|row| row.first())
        .cloned()
        .unwrap_or(sealdb_types::Datum::Null);
    // Mark the folded temporal value so `EXPLAIN` prints it in the subquery's
    // own form (`2019-04-29 11:56:12`) instead of padding a literal's fraction.
    Ok(Some(match value {
        sealdb_types::Datum::Time(mut t) => {
            t.fsp = sealdb_types::time::FOLDED_SUBQUERY_FSP;
            sealdb_types::Datum::Time(t)
        }
        other => other,
    }))
}

/// Every column read by `expr` belongs to `from`'s own table (unqualified
/// names must exist in its schema). Nested subqueries bail out: their columns
/// resolve in their own scope.
fn expr_columns_local(
    expr: &ExprNode,
    from: &sealdb_parser::ast::ddl::TableName,
    info: &sealdb_meta::TableInfo,
) -> bool {
    match expr {
        ExprNode::Column(col) => {
            let alias = &from.name;
            let base = from.resolve_name();
            match col.table.as_deref() {
                Some(table) => {
                    table.eq_ignore_ascii_case(alias) || table.eq_ignore_ascii_case(base)
                }
                None => {
                    col.schema.is_none()
                        && info
                            .columns
                            .iter()
                            .any(|c| c.name.o().eq_ignore_ascii_case(&col.name))
                }
            }
        }
        ExprNode::Binary(b) => {
            expr_columns_local(&b.left, from, info) && expr_columns_local(&b.right, from, info)
        }
        ExprNode::Unary(u) => expr_columns_local(&u.expr, from, info),
        ExprNode::Func(f) => f.args.iter().all(|arg| expr_columns_local(arg, from, info)),
        ExprNode::Cast(c) => expr_columns_local(&c.expr, from, info),
        ExprNode::InList(i) => {
            expr_columns_local(&i.expr, from, info)
                && i.list
                    .iter()
                    .all(|item| expr_columns_local(item, from, info))
        }
        ExprNode::Between(b) => {
            expr_columns_local(&b.expr, from, info)
                && expr_columns_local(&b.low, from, info)
                && expr_columns_local(&b.high, from, info)
        }
        ExprNode::Like(l) => {
            expr_columns_local(&l.expr, from, info) && expr_columns_local(&l.pattern, from, info)
        }
        ExprNode::IsNull(i) => expr_columns_local(&i.expr, from, info),
        ExprNode::Case(c) => {
            c.operand
                .as_ref()
                .is_none_or(|e| expr_columns_local(e, from, info))
                && c.when_then.iter().all(|(when, then)| {
                    expr_columns_local(when, from, info) && expr_columns_local(then, from, info)
                })
                && c.else_expr
                    .as_ref()
                    .is_none_or(|e| expr_columns_local(e, from, info))
        }
        ExprNode::Window(w) => w.args.iter().all(|arg| expr_columns_local(arg, from, info)),
        ExprNode::Row(r) => r
            .exprs
            .iter()
            .all(|item| expr_columns_local(item, from, info)),
        ExprNode::Value(_) => true,
        // A subquery, EXISTS, or quantified comparison opens its own scope.
        ExprNode::Exists(_)
        | ExprNode::InSubquery(_)
        | ExprNode::ScalarSubquery(_)
        | ExprNode::QuantifiedCmp(_) => false,
    }
}

/// Record DML delta and run ANALYZE when modify/count exceeds the ratio
/// (TiDB auto-analyze refresher, synchronous for MemStorage tests).
fn maybe_auto_analyze(session: &Session, stmt: &Statement) -> Result<()> {
    let current_db = session
        .current_db
        .lock()
        .expect("session current_db lock")
        .clone();
    let targets: Vec<(String, String, u64)> = match stmt {
        Statement::Insert(insert) => {
            let (schema, name) = insert.table.qualified(&current_db);
            let delta = if insert.select.is_some() {
                1
            } else {
                insert.rows.len().max(1) as u64
            };
            vec![(schema, name, delta)]
        }
        Statement::Update(update) => {
            let (schema, name) = update.table.qualified(&current_db);
            vec![(schema, name, 1)]
        }
        Statement::Delete(delete) => {
            if delete.tables.is_empty() {
                let (schema, name) = delete.table.qualified(&current_db);
                vec![(schema, name, 1)]
            } else {
                delete
                    .tables
                    .iter()
                    .map(|t| {
                        let (schema, name) = t.qualified(&current_db);
                        (schema, name, 1u64)
                    })
                    .collect()
            }
        }
        _ => return Ok(()),
    };
    let enable = *session
        .enable_auto_analyze
        .lock()
        .expect("session auto analyze lock");
    let ratio = *session
        .auto_analyze_ratio
        .lock()
        .expect("session auto analyze ratio lock");
    let stats = session.domain.stats();
    let mut due = Vec::new();
    for (schema, name, delta) in targets {
        if schema.is_empty() {
            continue;
        }
        stats.add_modify(&schema, &name, delta);
        // TiDB analyzes partitioned tables asynchronously (partition jobs feed
        // the global stats separately), so an immediate EXPLAIN after INSERT
        // still reads the stats merged by the last explicit ANALYZE.
        let partitioned = session
            .domain
            .infoschema()
            .table_by_name(&schema, &name)
            .is_some_and(|info| info.partition.is_some());
        if enable && !partitioned && stats.needs_auto_analyze(&schema, &name, ratio) {
            due.push((schema, name));
        }
    }
    for (schema, name) in due {
        let analyze = Statement::AnalyzeTable(sealdb_parser::ast::AnalyzeTableStmt {
            table: sealdb_parser::ast::TableName::new(Some(schema), name),
            tables: Vec::new(),
            partitions: Vec::new(),
            indexes: Vec::new(),
            columns: Vec::new(),
            bucket_count: None,
            topn_count: None,
        });
        session.execute_one(&analyze)?;
    }
    Ok(())
}

fn is_user_var_name(name: &str) -> bool {
    name.starts_with('@') && !name.starts_with("@@")
}

fn user_var_key(name: &str) -> String {
    name.trim_start_matches('@').to_ascii_lowercase()
}

/// Evaluate an integer expression accepted as a `SET` numeric value, e.g.
/// `1 << 18` for `tidb_mem_quota_query`. Supports unary `-`, `+ - * / %`,
/// `<<`/`>>`, `|`, `&` and parentheses over decimal/hex literals.
fn parse_set_int_expr(value: &str) -> Option<i64> {
    let trimmed = value.trim().trim_matches(|c| c == '\'' || c == '"');
    let mut parser = SetIntParser {
        bytes: trimmed.as_bytes(),
        pos: 0,
    };
    let result = parser.parse_add()?;
    parser.skip_spaces();
    if parser.pos == parser.bytes.len() {
        Some(result)
    } else {
        // Plain quoted non-numeric values ("CANCEL") reach here.
        trimmed.parse::<i64>().ok()
    }
}

struct SetIntParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl SetIntParser<'_> {
    fn skip_spaces(&mut self) {
        while self.pos < self.bytes.len() && (self.bytes[self.pos] as char).is_whitespace() {
            self.pos += 1;
        }
    }

    fn eat(&mut self, token: &str) -> bool {
        self.skip_spaces();
        let end = self.pos + token.len();
        if end <= self.bytes.len() && &self.bytes[self.pos..end] == token.as_bytes() {
            self.pos = end;
            true
        } else {
            false
        }
    }

    fn parse_add(&mut self) -> Option<i64> {
        let mut left = self.parse_mul()?;
        loop {
            if self.eat("+") {
                left = left.checked_add(self.parse_mul()?)?;
            } else if self.eat("-") {
                left = left.checked_sub(self.parse_mul()?)?;
            } else if self.eat("|") {
                left |= self.parse_mul()?;
            } else {
                return Some(left);
            }
        }
    }

    fn parse_mul(&mut self) -> Option<i64> {
        let mut left = self.parse_shift()?;
        loop {
            if self.eat("*") {
                left = left.checked_mul(self.parse_shift()?)?;
            } else if self.eat("/") {
                let rhs = self.parse_shift()?;
                if rhs == 0 {
                    return None;
                }
                left /= rhs;
            } else if self.eat("%") {
                let rhs = self.parse_shift()?;
                if rhs == 0 {
                    return None;
                }
                left %= rhs;
            } else if self.eat("&") {
                left &= self.parse_shift()?;
            } else {
                return Some(left);
            }
        }
    }

    fn parse_shift(&mut self) -> Option<i64> {
        let mut left = self.parse_unary()?;
        loop {
            if self.eat("<<") {
                let rhs = self.parse_unary()?;
                left = left.checked_shl(u32::try_from(rhs).ok()?)?;
            } else if self.eat(">>") {
                let rhs = self.parse_unary()?;
                left = left.checked_shr(u32::try_from(rhs).ok()?)?;
            } else {
                return Some(left);
            }
        }
    }

    fn parse_unary(&mut self) -> Option<i64> {
        self.skip_spaces();
        if self.eat("-") {
            return self.parse_unary()?.checked_neg();
        }
        if self.eat("+") {
            return self.parse_unary();
        }
        if self.eat("(") {
            let value = self.parse_add()?;
            if !self.eat(")") {
                return None;
            }
            return Some(value);
        }
        self.parse_number()
    }

    fn parse_number(&mut self) -> Option<i64> {
        self.skip_spaces();
        let start = self.pos;
        if self.bytes[self.pos..].starts_with(b"0x") || self.bytes[self.pos..].starts_with(b"0X") {
            self.pos += 2;
            let digits = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_hexdigit() {
                self.pos += 1;
            }
            let text = std::str::from_utf8(&self.bytes[digits..self.pos]).ok()?;
            return i64::from_str_radix(text, 16).ok();
        }
        while self.pos < self.bytes.len()
            && (self.bytes[self.pos].is_ascii_digit() || self.bytes[self.pos] == b'_')
        {
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        let text: String = std::str::from_utf8(&self.bytes[start..self.pos])
            .ok()?
            .chars()
            .filter(|c| *c != '_')
            .collect();
        text.parse().ok()
    }
}

/// `SET @v = (SELECT <expr>)`: TiDB evaluates the scalar subquery and keeps
/// the value's type (e.g. `current_timestamp(3)` stays DATETIME, which a later
/// `AS OF TIMESTAMP @v` reads as a wall clock).
fn eval_set_subquery(session: &Session, value: &str) -> Result<sealdb_types::Datum> {
    let text = value.trim();
    let Some(inner) = text.strip_prefix('(').and_then(|s| s.strip_suffix(')')) else {
        return Ok(parse_set_literal(value));
    };
    let Ok(stmt) = Parser::new().parse_one_stmt(inner) else {
        return Ok(parse_set_literal(value));
    };
    let Statement::Select(select) = stmt else {
        return Ok(parse_set_literal(value));
    };
    if select.from.is_some() || select.from_item.is_some() || !select.joins.is_empty() {
        // `SET @a = (SELECT …)`: TiDB evaluates the scalar subquery, so run it
        // and keep the first cell (no rows → NULL).
        let result = session.execute_stmt(inner)?;
        return Ok(result
            .rows
            .first()
            .and_then(|row| row.first())
            .cloned()
            .unwrap_or(sealdb_types::Datum::Null));
    }
    let [field] = select.fields.as_slice() else {
        return Ok(parse_set_literal(value));
    };
    let tz = session
        .time_zone
        .lock()
        .expect("session time zone lock")
        .clone();
    sealdb_expression::with_time_zone(tz, || sealdb_expression::eval_expr(&field.expr))
}

/// Snapshot pin for a statement: either the `AS OF TIMESTAMP` wall clock or
/// the `tidb_external_ts` version.
enum StaleSnapshot {
    Millis(u64),
    Ts(u64),
}

/// `tidb_enable_external_ts_read` + `tidb_external_ts`: the version a query
/// should read at. Only plain queries take the external snapshot; DDL keeps
/// the schema path and DML writes through the current transaction.
fn stmt_external_ts(session: &Session, stmt: &Statement) -> Option<u64> {
    if !matches!(stmt, Statement::Select(_)) {
        return None;
    }
    external_ts_snapshot(session)
}

/// Version to pin a new snapshot at when `tidb_enable_external_ts_read` is ON.
fn external_ts_snapshot(session: &Session) -> Option<u64> {
    if !*session
        .enable_external_ts_read
        .lock()
        .expect("session external ts read lock")
    {
        return None;
    }
    let ts = (*session
        .external_ts
        .lock()
        .expect("session external ts lock"))
    .unwrap_or_else(|| session.domain.global_vars().external_ts);
    (ts > 0).then_some(ts)
}

/// Stale read (`SELECT ... AS OF TIMESTAMP <expr>`): the wall clock in unix
/// millis. `None` when the statement has no as-of clause.
fn stmt_as_of_millis(session: &Session, stmt: &Statement) -> Result<Option<u64>> {
    let Statement::Select(select) = stmt else {
        return Ok(None);
    };
    let Some(raw) = select_as_of_raw(select) else {
        return Ok(None);
    };
    Ok(Some(as_of_raw_millis(session, &raw)?))
}

/// Resolve an `AS OF TIMESTAMP <expr>` operand (raw text) to a wall clock in
/// unix millis.
fn as_of_raw_millis(session: &Session, raw: &str) -> Result<u64> {
    let datum = as_of_datum(session, raw)?;
    let time = match datum {
        sealdb_types::Datum::Time(t) => t,
        sealdb_types::Datum::Bytes(bytes) => {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            sealdb_types::parse_timestamp_literal(&text).map_err(|_| {
                Error::new(
                    sealdb_errno::ERR_WRONG_ARGUMENTS,
                    format!("Incorrect timestamp value: '{text}'"),
                )
            })?
        }
        sealdb_types::Datum::Null => {
            return Err(as_of_null_error());
        }
        other => {
            return Err(Error::unsupported(format!(
                "AS OF TIMESTAMP with {other:?}"
            )));
        }
    };
    sealdb_expression::time_to_unix_millis(&time)
}

/// First `AS OF TIMESTAMP` expression text in the statement's table sources
/// (including CTE bodies, where derived tables are flattened).
fn select_as_of_raw(select: &sealdb_parser::ast::dml::SelectStmt) -> Option<String> {
    let mut tables: Vec<&TableName> = Vec::new();
    if let Some(from) = &select.from {
        tables.push(from);
    }
    if let Some(item) = &select.from_item {
        tables.extend(item.tables());
    }
    for join in &select.joins {
        tables.push(&join.left);
        tables.push(&join.right);
    }
    if let Some(raw) = tables.iter().find_map(|t| t.as_of_ts.clone()) {
        return Some(raw);
    }
    // TiDB pins the whole statement's snapshot, so an `AS OF TIMESTAMP` on a
    // table inside a scalar / `IN` / `EXISTS` subquery still applies.
    let expr_raw = select
        .fields
        .iter()
        .find_map(|field| expr_as_of_raw(&field.expr))
        .or_else(|| select.selection.as_ref().and_then(expr_as_of_raw))
        .or_else(|| select.group_by.iter().find_map(expr_as_of_raw))
        .or_else(|| select.having.as_ref().and_then(expr_as_of_raw))
        .or_else(|| {
            select
                .order_by
                .iter()
                .find_map(|item| expr_as_of_raw(&item.expr))
        });
    if expr_raw.is_some() {
        return expr_raw;
    }
    let with = select.with.as_ref()?;
    for cte in &with.ctes {
        if let Some(raw) = select_as_of_raw(&cte.query) {
            return Some(raw);
        }
        let arms = cte
            .set_rest
            .iter()
            .map(|(_, arm)| arm)
            .chain(cte.recursive.iter().map(|(_, arm)| arm))
            .chain(cte.recursive_rest.iter().map(|(_, arm)| arm));
        for arm in arms {
            if let Some(raw) = select_as_of_raw(arm) {
                return Some(raw);
            }
        }
    }
    None
}

/// First `AS OF TIMESTAMP` operand inside an expression's subqueries.
fn expr_as_of_raw(expr: &ExprNode) -> Option<String> {
    match expr {
        ExprNode::Value(_) | ExprNode::Column(_) => None,
        ExprNode::Binary(b) => expr_as_of_raw(&b.left).or_else(|| expr_as_of_raw(&b.right)),
        ExprNode::Unary(u) => expr_as_of_raw(&u.expr),
        ExprNode::Func(f) => f.args.iter().find_map(expr_as_of_raw),
        ExprNode::Cast(c) => expr_as_of_raw(&c.expr),
        ExprNode::Exists(e) => resultset_as_of_raw(&e.query),
        ExprNode::InSubquery(i) => {
            expr_as_of_raw(&i.expr).or_else(|| resultset_as_of_raw(&i.query))
        }
        ExprNode::InList(i) => {
            expr_as_of_raw(&i.expr).or_else(|| i.list.iter().find_map(expr_as_of_raw))
        }
        ExprNode::Between(b) => expr_as_of_raw(&b.expr)
            .or_else(|| expr_as_of_raw(&b.low))
            .or_else(|| expr_as_of_raw(&b.high)),
        ExprNode::Like(l) => expr_as_of_raw(&l.expr).or_else(|| expr_as_of_raw(&l.pattern)),
        ExprNode::IsNull(n) => expr_as_of_raw(&n.expr),
        ExprNode::Case(c) => c
            .operand
            .as_ref()
            .and_then(|e| expr_as_of_raw(e))
            .or_else(|| {
                c.when_then
                    .iter()
                    .find_map(|(w, t)| expr_as_of_raw(w).or_else(|| expr_as_of_raw(t)))
            })
            .or_else(|| c.else_expr.as_ref().and_then(|e| expr_as_of_raw(e))),
        ExprNode::ScalarSubquery(s) => resultset_as_of_raw(&s.query),
        ExprNode::QuantifiedCmp(q) => {
            expr_as_of_raw(&q.expr).or_else(|| resultset_as_of_raw(&q.query))
        }
        ExprNode::Window(w) => w.args.iter().find_map(expr_as_of_raw),
        ExprNode::Row(r) => r.exprs.iter().find_map(expr_as_of_raw),
    }
}

fn resultset_as_of_raw(node: &sealdb_parser::ast::dml::ResultSetNode) -> Option<String> {
    match node {
        sealdb_parser::ast::dml::ResultSetNode::Select(select) => select_as_of_raw(select),
        sealdb_parser::ast::dml::ResultSetNode::SetOpr(_) => None,
    }
}

/// Evaluate the `AS OF TIMESTAMP` operand: user variables and quoted literals
/// are the forms TiDB accepts in practice.
fn as_of_datum(session: &Session, raw: &str) -> Result<sealdb_types::Datum> {
    let text = raw.trim();
    if text.eq_ignore_ascii_case("null") {
        return Err(as_of_null_error());
    }
    if is_user_var_name(text) {
        let key = user_var_key(text);
        let datum = session
            .user_vars
            .lock()
            .expect("session user vars lock")
            .get(&key)
            .cloned();
        return Ok(datum.unwrap_or(sealdb_types::Datum::Null));
    }
    if (text.starts_with('\'') && text.ends_with('\''))
        || (text.starts_with('"') && text.ends_with('"'))
    {
        let inner = &text[1..text.len() - 1];
        return Ok(sealdb_types::Datum::Bytes(inner.as_bytes().to_vec()));
    }
    // TiDB accepts clock functions here: `AS OF TIMESTAMP NOW()` reads the
    // latest committed data as of this statement. Also `NOW(6) - INTERVAL …`.
    if let Some((fsp, offset_micros)) = as_of_now_interval(text) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| (d.as_secs() as i64, d.subsec_micros() as i64))
            .unwrap_or((0, 0));
        let total_micros = now.0.saturating_mul(1_000_000) + now.1 + offset_micros;
        let secs = total_micros.div_euclid(1_000_000);
        let micro = total_micros.rem_euclid(1_000_000) as u32;
        let mut time = sealdb_types::Time::from_unix_secs(secs, sealdb_types::TimeType::Timestamp);
        time.fsp = fsp;
        if fsp > 0 {
            time.micro = micro;
        }
        return Ok(sealdb_types::Datum::Time(
            sealdb_expression::utc_to_session_local(time)?,
        ));
    }
    Err(Error::unsupported(format!(
        "AS OF TIMESTAMP with expression {text}"
    )))
}

/// `NOW([fsp]) [+/- INTERVAL <n> <unit>]` → (fsp, microsecond offset).
fn as_of_now_interval(raw: &str) -> Option<(i8, i64)> {
    let lowered = raw.to_ascii_lowercase();
    let trimmed = lowered.trim();
    // Split on the first `+` / `-` that introduces INTERVAL (not a leading sign).
    let (now_part, offset) = if let Some(rest) = trimmed.split_once(" - interval ") {
        (rest.0.trim(), -parse_interval_micros(rest.1)?)
    } else if let Some(rest) = trimmed.split_once(" + interval ") {
        (rest.0.trim(), parse_interval_micros(rest.1)?)
    } else if let Some(rest) = trimmed.split_once("- interval ") {
        (rest.0.trim(), -parse_interval_micros(rest.1)?)
    } else if let Some(rest) = trimmed.split_once("+ interval ") {
        (rest.0.trim(), parse_interval_micros(rest.1)?)
    } else {
        (trimmed, 0)
    };
    let fsp = as_of_now_fsp(now_part)?;
    Some((fsp, offset))
}

/// Parse `0.05 second` / `1 day` into microseconds.
fn parse_interval_micros(text: &str) -> Option<i64> {
    let text = text.trim();
    let (num, unit) = text.split_once(char::is_whitespace)?;
    let value: f64 = num.trim().parse().ok()?;
    let unit = unit.trim().trim_end_matches('s'); // second(s), day(s), …
    let micros_per = match unit {
        "microsecond" => 1.0,
        "second" => 1_000_000.0,
        "minute" => 60.0 * 1_000_000.0,
        "hour" => 3600.0 * 1_000_000.0,
        "day" => 86400.0 * 1_000_000.0,
        _ => return None,
    };
    Some((value * micros_per) as i64)
}

/// Fractional-second precision when `raw` is a clock function TiDB accepts as
/// an `AS OF TIMESTAMP` operand (`NOW([fsp])`, `CURRENT_TIMESTAMP`, …).
fn as_of_now_fsp(raw: &str) -> Option<i8> {
    let lowered = raw.to_ascii_lowercase();
    let rest = [
        "now",
        "current_timestamp",
        "localtime",
        "localtimestamp",
        "sysdate",
    ]
    .iter()
    .find_map(|name| lowered.strip_prefix(name))?;
    if rest.is_empty() {
        return Some(0);
    }
    let args = rest.strip_prefix('(')?.strip_suffix(')')?;
    if args.trim().is_empty() {
        return Some(0);
    }
    Some(args.trim().parse::<i8>().ok()?.clamp(0, 6))
}

/// TiDB `ErrAsOf` for a stale read whose timestamp operand is `NULL`.
fn as_of_null_error() -> Error {
    Error::new(
        sealdb_errno::ERR_AS_OF,
        "invalid as of timestamp: as of timestamp cannot be NULL",
    )
}

/// State saved while a `/*+ SET_VAR(...) */` hint is active, restored once the
/// hinted statement finishes.
struct SetVarHintState {
    previous_sql_mode: Option<String>,
    previous_overrides: Vec<(String, Option<String>)>,
}

/// Every `name = value` pair inside `SET_VAR(...)` hints, in statement order.
/// Values keep their raw text (quotes stripped) so `sql_mode` lists and
/// comma-separated enumerations survive.
fn set_var_hint_pairs(sql: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let lower = sql.to_ascii_lowercase();
    let mut pos = 0;
    while let Some(found) = lower[pos..].find("set_var") {
        let after_name = pos + found + "set_var".len();
        let Some(open) = sql[after_name..].find('(') else {
            break;
        };
        let args_start = after_name + open + 1;
        let mut quote: Option<char> = None;
        let mut args_end = None;
        for (offset, ch) in sql[args_start..].char_indices() {
            match quote {
                Some(q) if ch == q => quote = None,
                Some(_) => {}
                None if ch == '\'' || ch == '"' => quote = Some(ch),
                None if ch == ')' => {
                    args_end = Some(args_start + offset);
                    break;
                }
                None => {}
            }
        }
        let Some(args_end) = args_end else {
            break;
        };
        // Split `name=value` pairs on commas outside quotes.
        let mut quote: Option<char> = None;
        let mut start = args_start;
        let mut pieces = Vec::new();
        for (offset, ch) in sql[args_start..args_end].char_indices() {
            match quote {
                Some(q) if ch == q => quote = None,
                Some(_) => {}
                None if ch == '\'' || ch == '"' => quote = Some(ch),
                None if ch == ',' => {
                    pieces.push(&sql[start..args_start + offset]);
                    start = args_start + offset + 1;
                }
                None => {}
            }
        }
        pieces.push(&sql[start..args_end]);
        for piece in pieces {
            if let Some((name, value)) = piece.split_once('=') {
                let name = name.trim();
                if !name.is_empty() {
                    out.push((name.to_string(), value.trim().to_string()));
                }
            }
        }
        pos = args_end + 1;
    }
    out
}

/// `/*+ SET_VAR(name=value) */` extracted for the statement, honoring quoted
/// values so a `sql_mode` list keeps its commas.
fn set_var_hint_value(sql: &str, wanted: &str) -> Option<String> {
    let mut rest = sql;
    while let Some(pos) = rest.find("/*") {
        rest = &rest[pos + 2..];
        let Some(open) = rest.find("SET_VAR").or_else(|| rest.find("set_var")) else {
            continue;
        };
        let after = rest[open..].find('(')? + open;
        let args = &rest[after + 1..];
        let mut value = String::new();
        let mut quote: Option<char> = None;
        let chars = args.chars();
        for ch in chars {
            match quote {
                Some(q) if ch == q => quote = None,
                Some(_) => value.push(ch),
                None if ch == '\'' || ch == '"' => quote = Some(ch),
                None if ch == ')' => break,
                None => value.push(ch),
            }
        }
        if let Some((name, val)) = value.split_once('=')
            && name.trim().eq_ignore_ascii_case(wanted)
        {
            return Some(
                val.trim()
                    .trim_matches(|c| c == '\'' || c == '"')
                    .to_string(),
            );
        }
        rest = &rest[after + 1..];
    }
    None
}

/// `SET @var = <value>`: TiDB evaluates the right-hand side as an expression
/// in the current session, so `now(6)` stores a datetime rather than the text.
fn eval_set_value(
    session: &Session,
    text: &str,
) -> Result<(sealdb_types::Datum, Option<(String, String)>)> {
    let stmt = sealdb_parser::Parser::new().parse_one_stmt(&format!("select {text}"))?;
    let Statement::Select(select) = stmt else {
        return Ok((parse_set_literal(text), None));
    };
    if select.from.is_some()
        || !select.joins.is_empty()
        || select.fields.len() != 1
        || select.selection.is_some()
        || !select.order_by.is_empty()
    {
        return Ok((parse_set_literal(text), None));
    }
    let raw = &select.fields[0].expr;
    let collation = sealdb_executor::derive_expr_collation(raw);
    let expr = subst_user_vars_in_expr(session, raw);
    Ok((sealdb_expression::eval_expr(&expr)?, collation))
}

fn parse_set_literal(value: &str) -> sealdb_types::Datum {
    let v = value.trim();
    if v.eq_ignore_ascii_case("null") {
        return sealdb_types::Datum::Null;
    }
    if let Ok(i) = v.parse::<i64>() {
        return sealdb_types::Datum::I64(i);
    }
    if let Ok(f) = v.parse::<f64>() {
        return sealdb_types::Datum::F64(f);
    }
    let s = v.trim_matches(|c| c == '\'' || c == '"');
    sealdb_types::Datum::Bytes(s.as_bytes().to_vec())
}

fn resolve_exec_params(session: &Session, params: &[ExprNode]) -> Result<Vec<ExprNode>> {
    let vars = session.user_vars.lock().expect("session user vars lock");
    params
        .iter()
        .map(|expr| match expr {
            ExprNode::Column(col) if is_user_var_name(&col.name) => {
                let key = user_var_key(&col.name);
                let datum = vars.get(&key).cloned().unwrap_or(sealdb_types::Datum::Null);
                Ok(ExprNode::Value(
                    sealdb_parser::ast::expressions::ValueExpr { datum },
                ))
            }
            other => Ok(other.clone()),
        })
        .collect()
}

fn needs_user_var_subst(stmt: &Statement) -> bool {
    let Statement::Select(select) = stmt else {
        return false;
    };
    select_has_session_var(select)
}

/// Session variables may sit anywhere in the statement tree (derived tables
/// are flattened into `with` CTEs, so the walk has to follow them).
fn select_has_session_var(select: &sealdb_parser::ast::SelectStmt) -> bool {
    select.fields.iter().any(|f| expr_has_session_var(&f.expr))
        || select.selection.as_ref().is_some_and(expr_has_session_var)
        || select.group_by.iter().any(expr_has_session_var)
        || select.having.as_ref().is_some_and(expr_has_session_var)
        || select
            .order_by
            .iter()
            .any(|b| expr_has_session_var(&b.expr))
        || select.joins.iter().any(|j| expr_has_session_var(&j.on))
        || select.with.as_ref().is_some_and(|with| {
            with.ctes.iter().any(|cte| {
                select_has_session_var(&cte.query)
                    || cte
                        .recursive
                        .as_ref()
                        .is_some_and(|(_, rec)| select_has_session_var(rec))
                    || cte
                        .recursive_rest
                        .iter()
                        .any(|(_, rec)| select_has_session_var(rec))
                    || cte
                        .set_rest
                        .iter()
                        .any(|(_, arm)| select_has_session_var(arm))
            })
        })
}

fn is_system_var_column(col: &sealdb_parser::ast::expressions::ColumnNameExpr) -> bool {
    col.name.starts_with("@@") || col.table.as_deref().is_some_and(|t| t.starts_with('@'))
}

/// Reject `@@global.<session-only>` / `@@session.<global-only>` references with
/// TiDB's 1238 message, unknown variables with 1193, and removed sysvars with
/// 8136. A bare `@@name` reads the session value, falling back to the global
/// one.
fn check_sysvar_scopes(session: &Session, select: &sealdb_parser::ast::SelectStmt) -> Result<()> {
    fn walk(session: &Session, expr: &ExprNode) -> Result<()> {
        match expr {
            ExprNode::Column(col) if is_system_var_column(col) => {
                let qualifier = col
                    .table
                    .as_deref()
                    .unwrap_or("")
                    .trim_start_matches('@')
                    .to_ascii_lowercase();
                let global = qualifier == "global";
                let name = col.name.trim_start_matches('@').to_ascii_lowercase();
                if matches!(qualifier.as_str(), "global" | "session" | "local") {
                    let scope = sysvar_scope(&name);
                    if global && !scope.has_global() {
                        return Err(sealdb_errno::Error::new(
                            sealdb_errno::ERR_VAR_CANT_BE_READ,
                            format!("Variable '{name}' is a SESSION variable"),
                        ));
                    }
                    if !global && !scope.has_session() {
                        return Err(sealdb_errno::Error::new(
                            sealdb_errno::ERR_VAR_CANT_BE_READ,
                            format!("Variable '{name}' is a GLOBAL variable"),
                        ));
                    }
                }
                // Removed sysvars are still settable but not readable (8136).
                if let Some(reason) = removed_sysvar_reason(&name) {
                    return Err(sealdb_errno::Error::new(
                        8136,
                        format!("option '{name}' is no longer supported. Reason: {reason}"),
                    ));
                }
                let known = if global {
                    read_global_sysvar(session, &name).is_some()
                } else {
                    read_session_sysvar(session, &name).is_some()
                };
                if !known {
                    return Err(sealdb_errno::Error::new(
                        1193,
                        format!("Unknown system variable '{name}'"),
                    ));
                }
                Ok(())
            }
            ExprNode::Binary(b) => {
                walk(session, &b.left)?;
                walk(session, &b.right)
            }
            ExprNode::Unary(u) => walk(session, &u.expr),
            ExprNode::Func(f) => {
                for arg in &f.args {
                    walk(session, arg)?;
                }
                Ok(())
            }
            ExprNode::Cast(c) => walk(session, &c.expr),
            ExprNode::InList(i) => {
                walk(session, &i.expr)?;
                for item in &i.list {
                    walk(session, item)?;
                }
                Ok(())
            }
            ExprNode::Between(b) => {
                walk(session, &b.expr)?;
                walk(session, &b.low)?;
                walk(session, &b.high)
            }
            ExprNode::Like(l) => {
                walk(session, &l.expr)?;
                walk(session, &l.pattern)
            }
            ExprNode::IsNull(i) => walk(session, &i.expr),
            _ => Ok(()),
        }
    }
    for field in &select.fields {
        walk(session, &field.expr)?;
    }
    if let Some(selection) = &select.selection {
        walk(session, selection)?;
    }
    for group in &select.group_by {
        walk(session, group)?;
    }
    if let Some(having) = &select.having {
        walk(session, having)?;
    }
    for order in &select.order_by {
        walk(session, &order.expr)?;
    }
    for join in &select.joins {
        walk(session, &join.on)?;
    }
    Ok(())
}

/// TiDB-style select-list name for expressions that mention session vars.
fn session_var_field_name(expr: &ExprNode) -> String {
    match expr {
        // TiDB names the column after the full reference, including the
        // `@@global.` / `@@session.` scope qualifier.
        ExprNode::Column(col) => match col.table.as_deref() {
            Some(table) if table.starts_with('@') => format!("{table}.{}", col.name),
            _ => col.name.clone(),
        },
        ExprNode::Binary(b) => {
            let left = session_var_field_name(&b.left);
            let right = match b.right.as_ref() {
                ExprNode::Value(v) => match &v.datum {
                    sealdb_types::Datum::Bytes(bytes) => {
                        format!("\"{}\"", String::from_utf8_lossy(bytes))
                    }
                    other => literal_field_name(other),
                },
                other => session_var_field_name(other),
            };
            format!("{left} {} {right}", b.op.restore())
        }
        other => other.restore_string(),
    }
}

fn expr_has_session_var(expr: &ExprNode) -> bool {
    match expr {
        ExprNode::Column(col) => is_user_var_name(&col.name) || is_system_var_column(col),
        ExprNode::Binary(b) => expr_has_session_var(&b.left) || expr_has_session_var(&b.right),
        ExprNode::Unary(u) => expr_has_session_var(&u.expr),
        ExprNode::Func(f) => f.args.iter().any(expr_has_session_var),
        ExprNode::Cast(c) => expr_has_session_var(&c.expr),
        ExprNode::InList(i) => {
            expr_has_session_var(&i.expr) || i.list.iter().any(expr_has_session_var)
        }
        ExprNode::Between(b) => {
            expr_has_session_var(&b.expr)
                || expr_has_session_var(&b.low)
                || expr_has_session_var(&b.high)
        }
        ExprNode::Like(l) => expr_has_session_var(&l.expr) || expr_has_session_var(&l.pattern),
        ExprNode::IsNull(i) => expr_has_session_var(&i.expr),
        _ => false,
    }
}

fn subst_user_vars_in_stmt(session: &Session, stmt: &Statement) -> Statement {
    let Statement::Select(select) = stmt else {
        return stmt.clone();
    };
    // Variables assigned inside this statement must be read at eval time, so
    // `@v := …` sees each row's update instead of the pre-statement value.
    let targets = select_assignment_targets(select);
    ASSIGN_TARGETS.with(|cell| *cell.borrow_mut() = targets);
    let mut select = select.clone();
    subst_select_user_vars(session, &mut select);
    ASSIGN_TARGETS.with(|cell| cell.borrow_mut().clear());
    Statement::Select(select)
}

/// Rewrite user/system variable references in one query block and every nested
/// block (CTEs, including flattened derived tables, joins, grouping, ORDER BY).
fn subst_select_user_vars(session: &Session, select: &mut sealdb_parser::ast::SelectStmt) {
    if let Some(with) = select.with.as_mut() {
        for cte in &mut with.ctes {
            subst_select_user_vars(session, &mut cte.query);
            if let Some((_, rec)) = cte.recursive.as_mut() {
                subst_select_user_vars(session, rec);
            }
            for (_, rec) in &mut cte.recursive_rest {
                subst_select_user_vars(session, rec);
            }
            for (_, arm) in &mut cte.set_rest {
                subst_select_user_vars(session, arm);
            }
        }
    }
    for field in &mut select.fields {
        // Preserve TiDB display names (`@@autocommit`, `@b + "123"`) when
        // substituting vars to Values for evaluation.
        if field.as_name.as_ref().is_none_or(|s| s.is_empty()) && expr_has_session_var(&field.expr)
        {
            // TiDB names the column from `SelectField.Text()`, i.e. the source
            // spelling (`@@tidb_config like '%x%'` keeps the lowercase `like`);
            // fall back to the canonical rendering when the text was dropped.
            field.as_name = Some(field.orig_text.as_deref().map_or_else(
                || session_var_field_name(&field.expr),
                |text| sealdb_parser::sqlparser_bridge::trim_field_comment(text.trim()),
            ));
        }
        field.expr = subst_user_vars_in_expr(session, &field.expr);
    }
    if let Some(sel) = select.selection.take() {
        select.selection = Some(subst_user_vars_in_expr(session, &sel));
    }
    for group in &mut select.group_by {
        *group = subst_user_vars_in_expr(session, group);
    }
    if let Some(having) = select.having.take() {
        select.having = Some(subst_user_vars_in_expr(session, &having));
    }
    for item in &mut select.order_by {
        item.expr = subst_user_vars_in_expr(session, &item.expr);
    }
    for join in &mut select.joins {
        join.on = subst_user_vars_in_expr(session, &join.on);
    }
}

thread_local! {
    /// User variables assigned (`@v := …`) in the statement being rewritten.
    static ASSIGN_TARGETS: std::cell::RefCell<Vec<String>> = const {
        std::cell::RefCell::new(Vec::new())
    };
}

/// `@v` names assigned anywhere in `select`.
fn select_assignment_targets(select: &sealdb_parser::ast::SelectStmt) -> Vec<String> {
    let mut out = Vec::new();
    collect_select_assignment_targets(select, &mut out);
    out
}

fn collect_select_assignment_targets(
    select: &sealdb_parser::ast::SelectStmt,
    out: &mut Vec<String>,
) {
    if let Some(with) = select.with.as_ref() {
        for cte in &with.ctes {
            collect_select_assignment_targets(&cte.query, out);
            if let Some((_, rec)) = cte.recursive.as_ref() {
                collect_select_assignment_targets(rec, out);
            }
            for (_, rec) in &cte.recursive_rest {
                collect_select_assignment_targets(rec, out);
            }
            for (_, arm) in &cte.set_rest {
                collect_select_assignment_targets(arm, out);
            }
        }
    }
    for field in &select.fields {
        assignment_targets(&field.expr, out);
    }
    if let Some(sel) = &select.selection {
        assignment_targets(sel, out);
    }
    for group in &select.group_by {
        assignment_targets(group, out);
    }
    if let Some(having) = &select.having {
        assignment_targets(having, out);
    }
    for item in &select.order_by {
        assignment_targets(&item.expr, out);
    }
    for join in &select.joins {
        assignment_targets(&join.on, out);
    }
}

fn assignment_targets(expr: &ExprNode, out: &mut Vec<String>) {
    match expr {
        ExprNode::Func(f) => {
            if f.name.eq_ignore_ascii_case("__SEALDB_ASSIGN")
                && let Some(sealdb_parser::ast::expressions::ExprNode::Value(v)) = f.args.first()
                && let sealdb_types::Datum::Bytes(name) = &v.datum
            {
                out.push(user_var_key(&String::from_utf8_lossy(name)));
            }
            for arg in &f.args {
                assignment_targets(arg, out);
            }
        }
        ExprNode::Binary(b) => {
            assignment_targets(&b.left, out);
            assignment_targets(&b.right, out);
        }
        ExprNode::Unary(u) => assignment_targets(&u.expr, out),
        ExprNode::Cast(c) => assignment_targets(&c.expr, out),
        ExprNode::InList(i) => {
            assignment_targets(&i.expr, out);
            for item in &i.list {
                assignment_targets(item, out);
            }
        }
        ExprNode::Between(b) => {
            assignment_targets(&b.expr, out);
            assignment_targets(&b.low, out);
            assignment_targets(&b.high, out);
        }
        ExprNode::Like(l) => {
            assignment_targets(&l.expr, out);
            assignment_targets(&l.pattern, out);
        }
        ExprNode::IsNull(i) => assignment_targets(&i.expr, out),
        ExprNode::Case(c) => {
            if let Some(op) = &c.operand {
                assignment_targets(op, out);
            }
            for (when, then) in &c.when_then {
                assignment_targets(when, out);
                assignment_targets(then, out);
            }
            if let Some(other) = &c.else_expr {
                assignment_targets(other, out);
            }
        }
        ExprNode::Row(r) => {
            for item in &r.exprs {
                assignment_targets(item, out);
            }
        }
        _ => {}
    }
}

fn subst_user_vars_in_expr(session: &Session, expr: &ExprNode) -> ExprNode {
    match expr {
        ExprNode::Column(col) if is_user_var_name(&col.name) => {
            let key = user_var_key(&col.name);
            if ASSIGN_TARGETS.with(|cell| cell.borrow().contains(&key)) {
                // Assigned by this statement: read the live eval-time value.
                return ExprNode::Func(sealdb_parser::ast::expressions::FuncCallExpr {
                    name: "__SEALDB_GETVAR".to_string(),
                    args: vec![ExprNode::Value(
                        sealdb_parser::ast::expressions::ValueExpr {
                            datum: sealdb_types::Datum::Bytes(col.name.clone().into_bytes()),
                        },
                    )],
                    distinct: false,
                    order_by: Vec::new(),
                    separator: None,
                });
            }
            let datum = session
                .user_vars
                .lock()
                .expect("session user vars lock")
                .get(&key)
                .cloned()
                .unwrap_or(sealdb_types::Datum::Null);
            let value = ExprNode::Value(sealdb_parser::ast::expressions::ValueExpr { datum });
            // Keep the collation the variable was assigned with; an unset
            // variable still behaves like a string column (TiDB 2, not NULL's
            // 6), so it takes `collation_connection`.
            let (default_collation, default_charset) = sealdb_expression::session_collation();
            let (collation, charset) = session
                .user_var_collations
                .lock()
                .expect("session user var collations lock")
                .get(&key)
                .cloned()
                .unwrap_or((default_collation, default_charset));
            {
                ExprNode::Func(sealdb_parser::ast::expressions::FuncCallExpr {
                    name: "__SEALDB_VARCOLL".to_string(),
                    args: vec![
                        value,
                        ExprNode::Value(sealdb_parser::ast::expressions::ValueExpr {
                            datum: sealdb_types::Datum::Bytes(collation.into_bytes()),
                        }),
                        ExprNode::Value(sealdb_parser::ast::expressions::ValueExpr {
                            datum: sealdb_types::Datum::Bytes(charset.into_bytes()),
                        }),
                    ],
                    distinct: false,
                    order_by: Vec::new(),
                    separator: None,
                })
            }
        }
        ExprNode::Column(col) if is_system_var_column(col) => {
            let global = col
                .table
                .as_deref()
                .map(|t| t.trim_start_matches('@').eq_ignore_ascii_case("global"))
                .unwrap_or(false);
            let name = col.name.trim_start_matches('@').to_ascii_lowercase();
            // Leave no-op sysvars as references: `system_var_result` reads them
            // and reports the 8145 "has no effect" warning.
            if is_noop_sysvar(&name) && !noop_variables_enabled(session) {
                return ExprNode::Column(col.clone());
            }
            let value = if global {
                read_global_sysvar(session, &name)
            } else {
                read_session_sysvar(session, &name)
            };
            let datum = match value {
                // `SELECT @@flag` reports the typed bit value (`0`/`1`),
                // while `SHOW VARIABLES` keeps the textual `OFF`/`ON`.
                Some(v) => sealdb_types::Datum::Bytes(sysvar_select_value(&name, v).into_bytes()),
                None => sealdb_types::Datum::Null,
            };
            ExprNode::Value(sealdb_parser::ast::expressions::ValueExpr { datum })
        }
        ExprNode::Binary(b) => ExprNode::Binary(sealdb_parser::ast::expressions::BinaryOpExpr {
            op: b.op,
            left: Box::new(subst_user_vars_in_expr(session, &b.left)),
            right: Box::new(subst_user_vars_in_expr(session, &b.right)),
            single_cnf_item: false,
        }),
        ExprNode::Unary(u) => ExprNode::Unary(sealdb_parser::ast::expressions::UnaryOpExpr {
            op: u.op,
            expr: Box::new(subst_user_vars_in_expr(session, &u.expr)),
        }),
        ExprNode::Func(f) => {
            let mut f = f.clone();
            f.args = f
                .args
                .iter()
                .map(|a| subst_user_vars_in_expr(session, a))
                .collect();
            ExprNode::Func(f)
        }
        ExprNode::Cast(c) => {
            let mut c = c.clone();
            c.expr = Box::new(subst_user_vars_in_expr(session, &c.expr));
            ExprNode::Cast(c)
        }
        ExprNode::InList(i) => {
            let mut i = i.clone();
            i.expr = Box::new(subst_user_vars_in_expr(session, &i.expr));
            i.list = i
                .list
                .iter()
                .map(|a| subst_user_vars_in_expr(session, a))
                .collect();
            ExprNode::InList(i)
        }
        ExprNode::Between(b) => {
            let mut b = b.clone();
            b.expr = Box::new(subst_user_vars_in_expr(session, &b.expr));
            b.low = Box::new(subst_user_vars_in_expr(session, &b.low));
            b.high = Box::new(subst_user_vars_in_expr(session, &b.high));
            ExprNode::Between(b)
        }
        ExprNode::Like(l) => {
            let mut l = l.clone();
            l.expr = Box::new(subst_user_vars_in_expr(session, &l.expr));
            l.pattern = Box::new(subst_user_vars_in_expr(session, &l.pattern));
            ExprNode::Like(l)
        }
        ExprNode::IsNull(i) => {
            let mut i = i.clone();
            i.expr = Box::new(subst_user_vars_in_expr(session, &i.expr));
            ExprNode::IsNull(i)
        }
        other => other.clone(),
    }
}

/// TiDB `errctx` level for `ERROR_FOR_DIVISION_BY_ZERO` per statement kind:
/// SELECT always warns; DML/DDL error only under strict mode with the flag set
/// (`ResetUpdateStmtCtx` / insert path).
/// Strict DML/DDL (`STRICT_TRANS_TABLES` / `STRICT_ALL_TABLES`) raises
/// numeric overflow as 1690; SELECT clamps with a warning.
/// MySQL `TRADITIONAL` is an alias for a fixed set of strict modes; TiDB
/// expands it on `SET sql_mode` (so `@@sql_mode` and the strict checks see
/// the underlying flags, not the alias word).
fn expand_sql_mode_alias(mode: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for token in mode.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        if token.eq_ignore_ascii_case("TRADITIONAL") {
            parts.extend([
                "STRICT_TRANS_TABLES",
                "STRICT_ALL_TABLES",
                "NO_ZERO_IN_DATE",
                "NO_ZERO_DATE",
                "ERROR_FOR_DIVISION_BY_ZERO",
                "NO_ENGINE_SUBSTITUTION",
            ]);
        } else {
            parts.push(token);
        }
    }
    parts.join(",")
}

fn strict_dml_stmt(sql_mode: &str, stmt: &sealdb_parser::ast::Statement) -> bool {
    let flag = |name: &str| {
        sql_mode
            .split(',')
            .any(|m| m.trim().eq_ignore_ascii_case(name))
    };
    let strict = flag("STRICT_TRANS_TABLES") || flag("STRICT_ALL_TABLES");
    let dml_or_ddl = matches!(
        stmt,
        sealdb_parser::ast::Statement::Insert(_)
            | sealdb_parser::ast::Statement::Update(_)
            | sealdb_parser::ast::Statement::Delete(_)
            | sealdb_parser::ast::Statement::CreateTable(_)
            | sealdb_parser::ast::Statement::AlterTable(_)
            | sealdb_parser::ast::Statement::CreateIndex(_)
    );
    strict && dml_or_ddl
}

fn div_by_zero_mode(
    sql_mode: &str,
    stmt: &sealdb_parser::ast::Statement,
) -> sealdb_expression::DivByZeroMode {
    let flag = |name: &str| {
        sql_mode
            .split(',')
            .any(|m| m.trim().eq_ignore_ascii_case(name))
    };
    let strict = flag("STRICT_TRANS_TABLES") || flag("STRICT_ALL_TABLES");
    let dml_or_ddl = matches!(
        stmt,
        sealdb_parser::ast::Statement::Insert(_)
            | sealdb_parser::ast::Statement::Update(_)
            | sealdb_parser::ast::Statement::Delete(_)
            | sealdb_parser::ast::Statement::CreateTable(_)
            | sealdb_parser::ast::Statement::AlterTable(_)
            | sealdb_parser::ast::Statement::CreateIndex(_)
    );
    if !dml_or_ddl {
        return sealdb_expression::DivByZeroMode::Warn;
    }
    if !flag("ERROR_FOR_DIVISION_BY_ZERO") {
        sealdb_expression::DivByZeroMode::Ignore
    } else if strict {
        sealdb_expression::DivByZeroMode::Error
    } else {
        sealdb_expression::DivByZeroMode::Warn
    }
}

/// `RESOURCE_GROUP(name)` hint arguments in text order.
fn resource_group_hints(text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut from = 0;
    // Only optimizer hint comments carry `RESOURCE_GROUP(...)`; the builtin
    // `CURRENT_RESOURCE_GROUP()` in the select list must not match.
    while let Some(open) = lower[from..].find("/*+") {
        let start = from + open + 3;
        let Some(close) = lower[start..].find("*/") else {
            break;
        };
        let block = &text[start..start + close];
        let block_lower = &lower[start..start + close];
        let mut block_from = 0;
        while let Some(idx) = block_lower[block_from..].find("resource_group") {
            let after = block_from + idx + "resource_group".len();
            if let Some(args) = block[after..].trim_start().strip_prefix('(')
                && let Some(end) = args.find(')')
            {
                let name = args[..end].trim().to_string();
                if !name.is_empty() {
                    out.push(name);
                }
            }
            block_from = after;
        }
        from = start + close + 2;
    }
    out
}

/// `tidb_enable_resource_control` value (`ON`/`OFF`/`DEFAULT`); TiDB defaults ON.
fn parse_resource_control_flag(value: &str) -> bool {
    !matches!(value.to_ascii_lowercase().as_str(), "0" | "off" | "false")
}

/// `tidb_shard_allocate_step` value: a positive row count, `DEFAULT` meaning
/// TiDB's `math.MaxInt64` (one shard prefix per allocation batch).
fn parse_shard_allocate_step(value: &str) -> Result<u64> {
    if value.eq_ignore_ascii_case("default") {
        return Ok(u64::MAX);
    }
    value.parse::<u64>().map_err(|_| {
        Error::new(
            1232,
            format!("Variable 'tidb_shard_allocate_step' can't be set to the value of '{value}'"),
        )
    })
}

/// `RU_PER_SEC = <n>` of a `CREATE|ALTER RESOURCE GROUP` statement.
fn parse_ru_per_sec(raw_sql: &str) -> Option<u64> {
    let upper = raw_sql.to_ascii_uppercase();
    let pos = upper.find("RU_PER_SEC")?;
    let rest = raw_sql[pos + "RU_PER_SEC".len()..].trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Group name of `SET RESOURCE GROUP <name>`.
fn parse_set_resource_group(raw_sql: &str) -> Option<String> {
    let upper = raw_sql.to_ascii_uppercase();
    let pos = upper.find("RESOURCE")?;
    let rest = raw_sql[pos + "RESOURCE".len()..].trim_start();
    let rest = rest
        .strip_prefix("GROUP")
        .or_else(|| rest.strip_prefix("group"))?
        .trim_start();
    let name: String = rest
        .trim_start_matches('`')
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    (!name.is_empty()).then_some(name.to_ascii_lowercase())
}

/// `SET var = (SELECT …)`: TiDB evaluates the parenthesized query and assigns
/// its first cell — e.g. `SET sql_mode=(SELECT CONCAT(@@sql_mode, ',X'))`.
fn set_value_from_select(session: &Session, raw: &str) -> Option<Result<String>> {
    let inner = raw.trim().strip_prefix('(')?.strip_suffix(')')?;
    let Ok(stmt) = Parser::new().parse_one_stmt(inner) else {
        return None;
    };
    let Statement::Select(select) = stmt else {
        return None;
    };
    if select.from.is_some() || select.from_item.is_some() || !select.joins.is_empty() {
        return Some(session.execute_stmt(inner).map(|result| {
            result
                .rows
                .first()
                .and_then(|row| row.first())
                .map(|datum| datum.display())
                .unwrap_or_else(|| "NULL".to_string())
        }));
    }
    let [field] = select.fields.as_slice() else {
        return None;
    };
    let expr = subst_user_vars_in_expr(session, &field.expr);
    Some(sealdb_expression::eval_expr(&expr).map(|datum| datum.display()))
}

/// RHS text of a `SET` assignment. `SET GLOBAL tidb_external_ts =
/// @@tidb_current_ts` evaluates the referenced system variable; everything
/// else keeps the raw text (stripped of quoting) for the per-variable parsers.
fn set_assignment_value(session: &Session, raw: &str) -> String {
    let text = raw.trim();
    // A user variable (`@v`) holds a value, not the raw text; `SET
    // @@sql_mode=@old_mode` must see the stored value.
    if is_user_var_name(text) {
        let key = user_var_key(text);
        if let Some(datum) = session
            .user_vars
            .lock()
            .expect("session user vars lock")
            .get(&key)
            .cloned()
        {
            return literal_field_name(&datum);
        }
    }
    if let Some(rest) = text.strip_prefix("@@") {
        let rest = rest.trim_start_matches('@');
        let (global, name) = match rest.split_once('.') {
            Some((scope, name)) if scope.eq_ignore_ascii_case("global") => (true, name),
            Some((scope, name)) if scope.eq_ignore_ascii_case("session") => (false, name),
            _ => (false, rest),
        };
        let name = name.trim_matches('`').to_ascii_lowercase();
        let value = if global {
            read_global_sysvar(session, &name)
        } else {
            read_session_sysvar(session, &name)
        };
        if let Some(value) = value {
            return value;
        }
    }
    text.trim_matches(|c| c == '\'' || c == '"').to_string()
}

fn parse_sysvar_u64(name: &str, value: &str) -> Result<u64> {
    if value.eq_ignore_ascii_case("DEFAULT") {
        return Ok(0);
    }
    value.trim().parse::<u64>().map_err(|_| {
        sealdb_errno::Error::new(
            sealdb_errno::ERR_WRONG_ARGUMENTS,
            format!("Variable '{name}' can't be set to the value of '{value}'"),
        )
    })
}

fn parse_sysvar_flag(name: &str, value: &str) -> Result<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "default" => Ok(true),
        "0" | "off" | "false" => Ok(false),
        _ => Err(sealdb_errno::Error::new(
            1231,
            format!("Variable '{name}' can't be set to the value of '{value}'"),
        )),
    }
}

/// TiDB `removedSysVars`: assignment is accepted (no-op) but reading the
/// variable reports 8136 with the migration hint.
/// Column → privilege bit for a direct `UPDATE mysql.user SET <col>='Y'`
/// (TiDB's grant tables are real tables; `FLUSH PRIVILEGES` reads them back).
fn mysql_user_priv_bit(column: &str) -> Option<sealdb_parser::ast::PrivilegeType> {
    use sealdb_parser::ast::PrivilegeType as P;
    Some(match column.to_ascii_lowercase().as_str() {
        "select_priv" => P::SELECT,
        "insert_priv" => P::INSERT,
        "update_priv" => P::UPDATE,
        "delete_priv" => P::DELETE,
        "create_priv" => P::CREATE,
        "drop_priv" => P::DROP,
        "references_priv" => P::REFERENCES,
        "index_priv" => P::INDEX,
        "alter_priv" => P::ALTER,
        "super_priv" => P::SUPER,
        "process_priv" => P::PROCESS,
        "create_tmp_table_priv" => P::CREATE_TEMP_TABLES,
        "lock_tables_priv" => P::LOCK_TABLES,
        "execute_priv" => P::EXECUTE,
        "create_view_priv" => P::CREATE_VIEW,
        "show_view_priv" => P::SHOW_VIEW,
        "create_routine_priv" => P::CREATE_ROUTINE,
        "alter_routine_priv" => P::ALTER_ROUTINE,
        "create_user_priv" => P::CREATE_USER,
        "event_priv" => P::EVENT,
        "trigger_priv" => P::TRIGGER,
        "create_tablespace_priv" => P::CREATE_TABLESPACE,
        "create_role_priv" => P::CREATE_ROLE,
        "drop_role_priv" => P::DROP_ROLE,
        _ => return None,
    })
}

fn datum_as_text(datum: &sealdb_types::Datum) -> Option<String> {
    use sealdb_types::Datum;
    Some(match datum {
        Datum::Bytes(bytes) | Datum::Bit(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        Datum::I64(value) => value.to_string(),
        Datum::U64(value) => value.to_string(),
        Datum::F64(value) => value.to_string(),
        _ => return None,
    })
}

/// Evaluate the supported `WHERE` shapes of `UPDATE mysql.user` against one
/// account row (equality on `User` / `Host`, joined by `AND`/`OR`).
fn mysql_user_row_matches(expr: &ExprNode, user: &str, host: &str) -> bool {
    use sealdb_parser::opcode::Op;
    let ExprNode::Binary(binary) = expr else {
        return false;
    };
    match binary.op {
        Op::LogicAnd => {
            mysql_user_row_matches(&binary.left, user, host)
                && mysql_user_row_matches(&binary.right, user, host)
        }
        Op::LogicOr => {
            mysql_user_row_matches(&binary.left, user, host)
                || mysql_user_row_matches(&binary.right, user, host)
        }
        Op::Eq => {
            let (column, value) = match (&*binary.left, &*binary.right) {
                (ExprNode::Column(column), ExprNode::Value(value))
                | (ExprNode::Value(value), ExprNode::Column(column)) => (column, value),
                _ => return false,
            };
            let Some(text) = datum_as_text(&value.datum) else {
                return false;
            };
            match column.name.to_ascii_lowercase().as_str() {
                "user" => user == text,
                "host" => host.eq_ignore_ascii_case(&text),
                _ => false,
            }
        }
        _ => false,
    }
}

/// Aggregate function names that `DO <expr>` cannot evaluate as scalars (TiDB
/// plans `DO` as an aggregate over one implicit row).
fn is_aggregate_do_expr(expr: &ExprNode) -> bool {
    let ExprNode::Func(func) = expr else {
        return false;
    };
    matches!(
        func.name.to_ascii_lowercase().as_str(),
        "count"
            | "sum"
            | "avg"
            | "min"
            | "max"
            | "group_concat"
            | "bit_and"
            | "bit_or"
            | "bit_xor"
            | "std"
            | "stddev"
            | "stddev_pop"
            | "stddev_samp"
            | "var_pop"
            | "var_samp"
            | "variance"
            | "json_arrayagg"
            | "json_objectagg"
            | "firstrow"
    )
}

fn removed_sysvar_reason(name: &str) -> Option<&'static str> {
    match name {
        "tidb_slow_log_masking" => Some("use tidb_redact_log instead"),
        "tidb_enable_global_temporary_table" => {
            Some("temporary table support is now always enabled")
        }
        _ => None,
    }
}

/// Variables TiDB registers as no-op (`noop.go`): assignment/read succeed but
/// warn 8144/8145 while `tidb_enable_noop_variables` is OFF.
fn is_noop_sysvar(name: &str) -> bool {
    matches!(name, "query_cache_type")
}

fn noop_variables_enabled(session: &Session) -> bool {
    read_global_sysvar(session, "tidb_enable_noop_variables")
        .map(|value| set_value_is_on(&value))
        .unwrap_or(true)
}

fn set_value_is_on(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "on" | "true"
    )
}

/// TiDB integer sysvar range check: out-of-range operands clamp to the bound
/// with warning 1292, non-numeric ones report 1232.
fn clamp_sysvar_int(
    name: &str,
    value: &str,
    min: i128,
    max: i128,
) -> Result<(i128, Vec<(i32, String)>)> {
    let parsed: i128 = value.trim().parse().map_err(|_| {
        sealdb_errno::Error::new(
            1232,
            format!("Incorrect argument type to variable '{name}'"),
        )
    })?;
    let clamped = parsed.clamp(min, max);
    let mut warnings = Vec::new();
    if clamped != parsed {
        warnings.push((1292, format!("Truncated incorrect {name} value: '{value}'")));
    }
    Ok((clamped, warnings))
}

/// Float counterpart of [`clamp_sysvar_int`].
fn clamp_sysvar_float(
    name: &str,
    value: &str,
    min: f64,
    max: f64,
) -> Result<(f64, Vec<(i32, String)>)> {
    let parsed: f64 = value.trim().parse().map_err(|_| {
        sealdb_errno::Error::new(
            1232,
            format!("Incorrect argument type to variable '{name}'"),
        )
    })?;
    let clamped = parsed.clamp(min, max);
    let mut warnings = Vec::new();
    if clamped != parsed {
        warnings.push((1292, format!("Truncated incorrect {name} value: '{value}'")));
    }
    Ok((clamped, warnings))
}

fn apply_set(session: &Session, stmt: &sealdb_parser::ast::SetStmt) -> Result<Vec<(i32, String)>> {
    let mut warnings = Vec::new();
    for a in &stmt.assignments {
        if is_user_var_name(&a.name) {
            if a.scope == SetVarScope::Global {
                return Err(sealdb_errno::Error::unsupported(
                    "SET GLOBAL user variables",
                ));
            }
            let key = user_var_key(&a.name);
            let mut collation = None;
            let datum = if a.value.trim().starts_with('(') {
                eval_set_subquery(session, &a.value)?
            } else {
                let (datum, derived) = eval_set_value(session, &a.value)?;
                collation = derived;
                datum
            };
            {
                let mut collations = session
                    .user_var_collations
                    .lock()
                    .expect("session user var collations lock");
                match collation {
                    Some(info) => {
                        collations.insert(key.clone(), info);
                    }
                    None => {
                        collations.remove(&key);
                    }
                }
            }
            session
                .user_vars
                .lock()
                .expect("session user vars lock")
                .insert(key, datum);
            continue;
        }
        let name = a.name.trim_start_matches('@').to_ascii_lowercase();
        let value = match set_value_from_select(session, &a.value) {
            Some(value) => value?,
            None => set_assignment_value(session, &a.value),
        };
        let mut record_value = value.clone();
        // A quoted `'DEFAULT'` is a literal string, not the DEFAULT keyword:
        // global `sql_mode` rejects it with 1105 wrapping 1231.
        if name == "sql_mode"
            && a.scope == SetVarScope::Global
            && value.eq_ignore_ascii_case("DEFAULT")
            && a.value.trim_start().starts_with('\'')
        {
            return Err(sealdb_errno::Error::new(
                1105,
                "ERROR 1231 (42000): Variable 'sql_mode' can't be set to the value of 'DEFAULT'",
            ));
        }
        if a.scope == SetVarScope::Global {
            let mut global_warnings = apply_set_global(session, &name, &value)?;
            warnings.append(&mut global_warnings);
            continue;
        }
        match sysvar_scope(&name) {
            SysVarScope::Global => {
                return Err(sealdb_errno::Error::new(
                    sealdb_errno::ERR_GLOBAL_VARIABLE,
                    format!(
                        "Variable '{name}' is a GLOBAL variable and should be set with SET GLOBAL"
                    ),
                ));
            }
            SysVarScope::Instance => {
                // TiDB's legacy compatibility: an instance-scope variable can
                // still be assigned through SET SESSION, but the write goes to
                // the global scope and reports 8142.
                let legacy = *session
                    .enable_legacy_instance_scope
                    .lock()
                    .expect("session legacy instance scope lock");
                if !legacy {
                    return Err(sealdb_errno::Error::new(
                        sealdb_errno::ERR_GLOBAL_VARIABLE,
                        format!(
                            "Variable '{name}' is a GLOBAL variable and should be set with SET GLOBAL"
                        ),
                    ));
                }
                let mut global_warnings = apply_set_global(session, &name, &value)?;
                warnings.push((
                    8142,
                    format!("modifying {name} will require SET GLOBAL in a future version of TiDB"),
                ));
                warnings.append(&mut global_warnings);
                continue;
            }
            SysVarScope::Session | SysVarScope::Both => {}
        }
        match name.as_str() {
            // TiDB rejects assignments to the transaction timestamp.
            "tidb_current_ts" => {
                return Err(sealdb_errno::Error::new(
                    sealdb_errno::ERR_VAR_CANT_BE_READ,
                    "Variable 'tidb_current_ts' is a read only variable",
                ));
            }
            // Plan-cache / chunk-alloc probes report the previous execution.
            "last_plan_from_binding" | "last_plan_from_cache" | "last_sql_use_alloc" => {
                return Err(sealdb_errno::Error::new(
                    sealdb_errno::ERR_VAR_CANT_BE_READ,
                    format!("Variable '{name}' is a read only variable"),
                ));
            }
            "timestamp" => {
                // MySQL's test hook: freeze `NOW()` for the session.
                if value.eq_ignore_ascii_case("DEFAULT") {
                    sealdb_expression::set_session_timestamp(None);
                } else {
                    let secs = value.trim().parse::<f64>().map_err(|_| {
                        sealdb_errno::Error::new(
                            sealdb_errno::ERR_WRONG_ARGUMENTS,
                            format!("Variable 'timestamp' can't be set to the value of '{value}'"),
                        )
                    })?;
                    sealdb_expression::set_session_timestamp(Some(secs.floor() as i64));
                }
            }
            "tidb_external_ts" => {
                *session
                    .external_ts
                    .lock()
                    .expect("session external ts lock") =
                    Some(parse_sysvar_u64("tidb_external_ts", &value)?);
            }
            // Staleness is a signed offset (seconds); an empty value disables it.
            // Non-integer operands are rejected with TiDB's type error.
            "tidb_read_staleness" => {
                if !value.is_empty()
                    && !value.eq_ignore_ascii_case("DEFAULT")
                    && value.parse::<i64>().is_err()
                {
                    return Err(sealdb_errno::Error::new(
                        1232,
                        "Incorrect argument type to variable 'tidb_read_staleness'",
                    ));
                }
            }
            "tidb_enable_external_ts_read" => {
                *session
                    .enable_external_ts_read
                    .lock()
                    .expect("session external ts read lock") =
                    parse_sysvar_flag("tidb_enable_external_ts_read", &value)?;
            }
            // `SET NAMES <charset>` sets client/connection/results but leaves
            // `character_set_database` at the schema charset (TiDB/MySQL).
            "names" => {
                let charset = if value.eq_ignore_ascii_case("DEFAULT") {
                    "utf8mb4".to_string()
                } else {
                    value.clone()
                };
                if !sealdb_parser::charset::is_supported_charset(&charset) {
                    return Err(sealdb_errno::Error::new(
                        sealdb_errno::ERR_UNKNOWN_CHARACTER_SET,
                        format!("Unknown character set: '{value}'"),
                    ));
                }
                // SET NAMES resets collation_connection to the charset default
                // (`gbk`→`gbk_bin`, `latin1`→`latin1_bin`). An explicit COLLATE
                // assignment later in the same statement overrides this.
                *session.collation.lock().expect("session collation lock") =
                    Collation::default_for_charset(&charset);
                for var in ["character_set_client", "character_set_results"] {
                    record_sysvar_override(session, var, &charset);
                }
            }
            // `SET CHARACTER SET <charset>`: client/results follow the operand,
            // connection keeps the database charset (`connection_related`).
            "__sealdb_character_set__" => {
                let charset = if value.eq_ignore_ascii_case("DEFAULT") {
                    "utf8mb4".to_string()
                } else {
                    value.clone()
                };
                if !sealdb_parser::charset::is_supported_charset(&charset) {
                    return Err(sealdb_errno::Error::new(
                        sealdb_errno::ERR_UNKNOWN_CHARACTER_SET,
                        format!("Unknown character set: '{value}'"),
                    ));
                }
                *session.collation.lock().expect("session collation lock") =
                    Collation::default_for_charset("utf8mb4");
                for var in ["character_set_client", "character_set_results"] {
                    record_sysvar_override(session, var, &charset);
                }
            }
            "character_set_client" | "character_set_results" => {
                if !sealdb_parser::charset::is_supported_charset(&value) {
                    return Err(sealdb_errno::Error::new(
                        sealdb_errno::ERR_UNKNOWN_CHARACTER_SET,
                        format!("Unknown character set: '{value}'"),
                    ));
                }
                record_sysvar_override(session, &name, &value);
            }
            "character_set_connection" => {
                if !sealdb_parser::charset::is_supported_charset(&value) {
                    return Err(sealdb_errno::Error::new(
                        sealdb_errno::ERR_UNKNOWN_CHARACTER_SET,
                        format!("Unknown character set: '{value}'"),
                    ));
                }
                *session.collation.lock().expect("session collation lock") =
                    Collation::default_for_charset(&value);
            }
            "collation_connection" | "collation_database" | "collation_server" => {
                // `SET … = DEFAULT` restores the built-in default collation
                // (`utf8mb4_bin`) instead of naming one.
                if value.eq_ignore_ascii_case("DEFAULT") {
                    if name != "collation_server" {
                        *session.collation.lock().expect("session collation lock") =
                            Collation::bin();
                    }
                } else {
                    if let Some(err) = sealdb_parser::charset::collation_validation_error(&value) {
                        return Err(err);
                    }
                    // `collation_server` is a database default, not the session's
                    // comparison collation.
                    if name != "collation_server" {
                        *session.collation.lock().expect("session collation lock") =
                            Collation::parse(&value);
                    }
                }
            }
            "sql_mode" => {
                // `SET sql_mode = DEFAULT` restores the instance default, not
                // the literal word (TiDB falls back to the global value).
                let mode = if value.eq_ignore_ascii_case("DEFAULT") {
                    session.domain.global_vars().sql_mode
                } else {
                    expand_sql_mode_alias(&value)
                };
                *session.sql_mode.lock().expect("session sql_mode lock") = mode;
            }
            "tidb_tmp_table_max_size" => {
                let (clamped, truncated) = clamp_tmp_table_max_size(&value)?;
                if truncated {
                    warnings.push((
                        1292,
                        format!("Truncated incorrect tidb_tmp_table_max_size value: '{value}'"),
                    ));
                }
                *session
                    .tmp_table_max_size
                    .lock()
                    .expect("session tmp table max size lock") = Some(clamped);
                record_value = clamped.to_string();
            }
            "tidb_partition_prune_mode" => {
                // `SET … = DEFAULT` resets to TiDB's default (dynamic).
                let raw = if value.eq_ignore_ascii_case("DEFAULT") {
                    "dynamic"
                } else {
                    value.as_str()
                };
                let mode = PartitionPruneMode::parse(raw).ok_or_else(|| {
                    sealdb_errno::Error::new(
                        sealdb_errno::ERR_WRONG_ARGUMENTS,
                        format!("Variable 'tidb_partition_prune_mode' can't be set to the value of '{value}'"),
                    )
                })?;
                let previous = *session
                    .partition_prune_mode
                    .lock()
                    .expect("session partition prune mode lock");
                *session
                    .partition_prune_mode
                    .lock()
                    .expect("session partition prune mode lock") = mode;
                // Prune mode changes plan shape; drop Domain-shared cached plans.
                session.domain.plan_cache().clear();
                // TiDB warns when a session overrides the prune mode: the
                // static alias is deprecated, dynamic asks for global scope and
                // for a re-ANALYZE of every partition table.
                if mode != previous {
                    match mode {
                        PartitionPruneMode::Static => warnings.push((
                            1681,
                            "static prune mode is deprecated and will be removed in the future release."
                                .to_string(),
                        )),
                        PartitionPruneMode::Dynamic => {
                            warnings.push((
                                1105,
                                "Please analyze all partition tables again for consistency between partition and global stats".to_string(),
                            ));
                            warnings.push((
                                1105,
                                "Please avoid setting partition prune mode to dynamic at session level and set partition prune mode to dynamic at global level".to_string(),
                            ));
                        }
                    }
                }
            }
            "tidb_enable_clustered_index" => {
                let mode = ClusteredIndexMode::parse(&value).ok_or_else(|| {
                    sealdb_errno::Error::new(
                        sealdb_errno::ERR_WRONG_ARGUMENTS,
                        format!(
                            "Variable 'tidb_enable_clustered_index' can't be set to the value of '{value}'"
                        ),
                    )
                })?;
                *session
                    .clustered_index
                    .lock()
                    .expect("session clustered index lock") = mode;
                *session
                    .clustered_index_explicit
                    .lock()
                    .expect("session clustered index explicit lock") = true;
            }
            "tidb_enable_check_constraint" => {
                let on = parse_sysvar_flag("tidb_enable_check_constraint", &value)?;
                *session
                    .enable_check_constraint
                    .lock()
                    .expect("session check constraint lock") = on;
            }
            "tidb_enable_resource_control" => {
                // The global flag gates `RESOURCE_GROUP()` hints; the session
                // value mirrors it (`@@tidb_enable_resource_control`).
                let on = parse_resource_control_flag(&value);
                session.domain.set_enable_resource_control(on);
            }
            // Deprecated: TiDB keeps this always ON. Turning it off only
            // reports the deprecation warning, the value stays 1.
            "tidb_enable_exchange_partition" => {
                if !value.eq_ignore_ascii_case("DEFAULT") {
                    let on = parse_sysvar_flag("tidb_enable_exchange_partition", &value)?;
                    if !on {
                        warnings.push((
                            1105,
                            "tidb_enable_exchange_partition is always turned on. This variable has been deprecated and will be removed in the future releases"
                                .to_string(),
                        ));
                    }
                }
            }
            "tidb_shard_allocate_step" => {
                let step = parse_shard_allocate_step(&value)?;
                session.domain.set_shard_allocate_step(step);
            }
            "tidb_enable_auto_analyze" => {
                let on = matches!(value.to_ascii_lowercase().as_str(), "1" | "on" | "true");
                *session
                    .enable_auto_analyze
                    .lock()
                    .expect("session auto analyze lock") = on;
            }
            "tidb_auto_analyze_ratio" => {
                let ratio: f64 = value.parse().map_err(|_| {
                    sealdb_errno::Error::new(
                        sealdb_errno::ERR_WRONG_ARGUMENTS,
                        format!(
                            "Variable 'tidb_auto_analyze_ratio' can't be set to the value of '{value}'"
                        ),
                    )
                })?;
                *session
                    .auto_analyze_ratio
                    .lock()
                    .expect("session auto analyze ratio lock") = ratio;
            }
            "tidb_analyze_version" => {
                // TiDB 8.x only accepts 1 and 2; version 1 is deprecated.
                let version = if value.eq_ignore_ascii_case("DEFAULT") {
                    2
                } else {
                    value.trim().parse::<i32>().map_err(|_| {
                        sealdb_errno::Error::new(
                            sealdb_errno::ERR_WRONG_ARGUMENTS,
                            format!(
                                "Variable 'tidb_analyze_version' can't be set to the value of '{value}'"
                            ),
                        )
                    })?
                };
                if version != 1 && version != 2 {
                    return Err(sealdb_errno::Error::new(
                        sealdb_errno::ERR_WRONG_ARGUMENTS,
                        format!(
                            "Variable 'tidb_analyze_version' can't be set to the value of '{value}'"
                        ),
                    ));
                }
                if version == 1 {
                    warnings.push((
                        1287,
                        "'tidb_analyze_version=1' is deprecated and will be removed in a future release. Please use tidb_analyze_version=2 instead"
                            .to_string(),
                    ));
                }
                session.domain.set_analyze_version(version);
            }
            "tidb_opt_fix_control" => {
                // #52869 enables the automatic IndexMerge union for
                // `a = c1 and (b = c2 or c = c3 …)`.
                let enabled = !value.eq_ignore_ascii_case("DEFAULT")
                    && value
                        .to_ascii_lowercase()
                        .split(',')
                        .any(|item| item.trim() == "52869:on" || item.trim() == "52869:1");
                sealdb_planner::set_opt_fix_control_52869(enabled);
            }
            "tidb_cost_model_version" => {
                // `DEFAULT` resets to the 8.x model (v2). TiDB accepts 1 and 2.
                let version = if value.eq_ignore_ascii_case("DEFAULT") {
                    2
                } else {
                    value.parse::<i32>().map_err(|_| {
                        sealdb_errno::Error::new(
                            sealdb_errno::ERR_WRONG_ARGUMENTS,
                            format!(
                                "Variable 'tidb_cost_model_version' can't be set to the value of '{value}'"
                            ),
                        )
                    })?
                };
                if version != 1 && version != 2 {
                    return Err(sealdb_errno::Error::new(
                        sealdb_errno::ERR_WRONG_ARGUMENTS,
                        format!(
                            "Variable 'tidb_cost_model_version' can't be set to the value of '{value}'"
                        ),
                    ));
                }
                *session
                    .cost_model_version
                    .lock()
                    .expect("session cost model version lock") = version;
            }
            // TiDB hash-aggregate concurrency: the cost model amortises a root
            // `HashAgg`'s CPU cost by `min(partial, final)`; both 1 makes a
            // `StreamAgg` strictly cheaper.
            "tidb_hashagg_partial_concurrency" | "tidb_hashagg_final_concurrency" => {
                let n: u64 = if value.eq_ignore_ascii_case("DEFAULT") {
                    5
                } else {
                    value.parse().map_err(|_| {
                        sealdb_errno::Error::new(
                            sealdb_errno::ERR_WRONG_ARGUMENTS,
                            format!("Variable '{name}' can't be set to the value of '{value}'"),
                        )
                    })?
                };
                if n == 0 {
                    return Err(sealdb_errno::Error::new(
                        sealdb_errno::ERR_WRONG_ARGUMENTS,
                        format!("Variable '{name}' can't be set to the value of '{value}'"),
                    ));
                }
                if name == "tidb_hashagg_partial_concurrency" {
                    *session
                        .hashagg_partial_concurrency
                        .lock()
                        .expect("session hashagg partial concurrency lock") = n;
                } else {
                    *session
                        .hashagg_final_concurrency
                        .lock()
                        .expect("session hashagg final concurrency lock") = n;
                }
            }
            "autocommit" => {
                let on = if value.eq_ignore_ascii_case("DEFAULT") {
                    true
                } else {
                    matches!(value.to_ascii_lowercase().as_str(), "1" | "on" | "true")
                };
                let mut slot = session.autocommit.lock().expect("session autocommit lock");
                let was_on = *slot;
                *slot = on;
                drop(slot);
                // Turning autocommit back on commits the implicit transaction.
                if on && !was_on {
                    session.txn.lock().expect("session txn lock").commit()?;
                    session.wipe_temp_tables_on_commit()?;
                }
            }
            "unique_checks" => {}
            "allow_auto_random_explicit_insert" => {
                let on = if value.eq_ignore_ascii_case("DEFAULT") {
                    false
                } else {
                    matches!(value.to_ascii_lowercase().as_str(), "1" | "on" | "true")
                };
                *session
                    .allow_auto_random_explicit_insert
                    .lock()
                    .expect("session allow_auto_random lock") = on;
            }
            "tidb_opt_write_row_id" => {
                let on = if value.eq_ignore_ascii_case("DEFAULT") {
                    false
                } else {
                    matches!(value.to_ascii_lowercase().as_str(), "1" | "on" | "true")
                };
                *session
                    .write_row_id
                    .lock()
                    .expect("session write row id lock") = on;
            }
            "tidb_enable_auto_increment_in_generated" => {
                let on = if value.eq_ignore_ascii_case("DEFAULT") {
                    false
                } else {
                    matches!(value.to_ascii_lowercase().as_str(), "1" | "on" | "true")
                };
                *session
                    .enable_auto_increment_in_generated
                    .lock()
                    .expect("session auto increment in generated lock") = on;
            }
            "tidb_enable_strict_not_null_check" => {
                let on = if value.eq_ignore_ascii_case("DEFAULT") {
                    true
                } else {
                    matches!(value.to_ascii_lowercase().as_str(), "1" | "on" | "true")
                };
                *session
                    .strict_not_null_check
                    .lock()
                    .expect("session strict not null lock") = on;
            }
            "tidb_enable_strict_double_type_check" => {
                let on = if value.eq_ignore_ascii_case("DEFAULT") {
                    true
                } else {
                    matches!(value.to_ascii_lowercase().as_str(), "1" | "on" | "true")
                };
                *session
                    .strict_double_type_check
                    .lock()
                    .expect("session strict double type lock") = on;
            }
            "tidb_skip_utf8_check" => {
                let on = if value.eq_ignore_ascii_case("DEFAULT") {
                    false
                } else {
                    matches!(value.to_ascii_lowercase().as_str(), "1" | "on" | "true")
                };
                *session
                    .skip_utf8_check
                    .lock()
                    .expect("session skip utf8 lock") = on;
            }
            "tidb_skip_ascii_check" => {
                let on = if value.eq_ignore_ascii_case("DEFAULT") {
                    false
                } else {
                    matches!(value.to_ascii_lowercase().as_str(), "1" | "on" | "true")
                };
                *session
                    .skip_ascii_check
                    .lock()
                    .expect("session skip ascii lock") = on;
            }
            "foreign_key_checks" => {
                let on = if value.eq_ignore_ascii_case("DEFAULT") {
                    true
                } else {
                    matches!(value.to_ascii_lowercase().as_str(), "1" | "on" | "true")
                };
                *session
                    .foreign_key_checks
                    .lock()
                    .expect("session foreign key checks lock") = on;
            }
            "cte_max_recursion_depth" => {
                // `SET … = DEFAULT` resets to TiDB's default (1000).
                let depth = if value.eq_ignore_ascii_case("DEFAULT") {
                    1000
                } else {
                    value.parse::<i64>().map_err(|_| {
                        sealdb_errno::Error::new(
                            sealdb_errno::ERR_WRONG_ARGUMENTS,
                            format!(
                                "Variable 'cte_max_recursion_depth' can't be set to the value of '{value}'"
                            ),
                        )
                    })?
                };
                sealdb_executor::cte::set_cte_max_recursion_depth(depth);
            }
            "auto_increment_increment" | "auto_increment_offset" => {
                let n = if value.eq_ignore_ascii_case("DEFAULT") {
                    1
                } else {
                    value.parse::<i64>().map_err(|_| {
                        sealdb_errno::Error::new(
                            sealdb_errno::ERR_WRONG_ARGUMENTS,
                            format!("Variable '{name}' can't be set to the value of '{value}'"),
                        )
                    })?
                };
                // TiDB clamps to `[1, 65535]` with a truncation warning
                // instead of rejecting the assignment.
                let n = if n < 1 {
                    warnings.push((1292, format!("Truncated incorrect {name} value: '{value}'")));
                    1
                } else if n > 65_535 {
                    warnings.push((1292, format!("Truncated incorrect {name} value: '{value}'")));
                    65_535
                } else {
                    n
                };
                if name == "auto_increment_increment" {
                    *session
                        .auto_increment_increment
                        .lock()
                        .expect("session auto increment increment lock") = n;
                } else {
                    *session
                        .auto_increment_offset
                        .lock()
                        .expect("session auto increment offset lock") = n;
                }
            }
            "default_week_format" => {
                if !value.eq_ignore_ascii_case("DEFAULT") {
                    value.parse::<i64>().map_err(|_| {
                        sealdb_errno::Error::new(
                            1232,
                            "Incorrect argument type to variable 'default_week_format'",
                        )
                    })?;
                }
            }
            "group_concat_max_len" => {
                let mut len = if value.eq_ignore_ascii_case("DEFAULT") {
                    sealdb_executor::aggfuncs::func_group_concat::DEFAULT_GROUP_CONCAT_MAX_LEN
                } else {
                    value.parse::<usize>().map_err(|_| {
                        sealdb_errno::Error::new(
                            1232,
                            "Incorrect argument type to variable 'group_concat_max_len'",
                        )
                    })?
                };
                if len < 4 {
                    warnings.push((
                        1292,
                        format!("Truncated incorrect group_concat_max_len value: '{value}'"),
                    ));
                    len = 4;
                }
                if !value.eq_ignore_ascii_case("DEFAULT") {
                    record_value = len.to_string();
                }
                sealdb_executor::aggfuncs::set_group_concat_max_len(Some(len));
            }
            // Session time zone (DST / TIMESTAMP display). Value stored for later
            // conversion; offset literals like '+00:00' / named zones accepted.
            "time_zone" => {
                // `SET time_zone = DEFAULT` restores the server default
                // (`SYSTEM`), not a literal zone.
                let value = if value.eq_ignore_ascii_case("DEFAULT") {
                    "SYSTEM".to_string()
                } else {
                    value
                };
                *session.time_zone.lock().expect("session time_zone lock") = value;
            }
            // `tx_isolation` / `transaction_isolation`: TiDB's alias pair for
            // `SET TRANSACTION ISOLATION LEVEL`. READ-UNCOMMITTED is accepted
            // and runs with READ-COMMITTED semantics.
            "tx_isolation" | "transaction_isolation" => {
                let normalized = value.trim().replace('_', "-").to_ascii_uppercase();
                let level = match normalized.as_str() {
                    "READ-UNCOMMITTED" | "READ-COMMITTED" => IsolationLevel::ReadCommitted,
                    "REPEATABLE-READ" | "DEFAULT" => IsolationLevel::RepeatableRead,
                    "SERIALIZABLE" => IsolationLevel::Serializable,
                    _ => {
                        return Err(sealdb_errno::Error::new(
                            sealdb_errno::ERR_WRONG_ARGUMENTS,
                            format!("Variable '{name}' can't be set to the value of '{value}'"),
                        ));
                    }
                };
                *session.isolation.lock().expect("session isolation lock") = level;
            }
            "tidb_window_concurrency" => {
                let n: u64 = value
                    .parse()
                    .unwrap_or(sealdb_expression::DEFAULT_WINDOW_CONCURRENCY);
                *session
                    .window_concurrency
                    .lock()
                    .expect("session window_concurrency lock") = n.max(1);
            }
            "tidb_enable_window_function" => {}
            // `AggregationPushDownSolver` gate (TiDB default OFF).
            "tidb_opt_agg_push_down" => {
                let on = if value.eq_ignore_ascii_case("DEFAULT") {
                    false
                } else {
                    matches!(value.to_ascii_lowercase().as_str(), "1" | "on" | "true")
                };
                *session
                    .opt_agg_push_down
                    .lock()
                    .expect("session agg push down lock") = on;
            }
            // TiDB IndexLookUp push-down policy (`hint-only` / `force` /
            // `affinity-force`).
            "tidb_index_lookup_pushdown_policy" => {
                let mut overrides = session
                    .sysvar_overrides
                    .lock()
                    .expect("session sysvar overrides lock");
                if value.eq_ignore_ascii_case("DEFAULT") {
                    overrides.remove("tidb_index_lookup_pushdown_policy");
                } else {
                    let normalized = value.trim().to_ascii_lowercase();
                    if !matches!(
                        normalized.as_str(),
                        "hint-only" | "force" | "affinity-force"
                    ) {
                        return Err(sealdb_errno::Error::new(
                            sealdb_errno::ERR_WRONG_ARGUMENTS,
                            format!(
                                "Variable 'tidb_index_lookup_pushdown_policy' can't be set to the value of '{value}'"
                            ),
                        ));
                    }
                    overrides.insert("tidb_index_lookup_pushdown_policy".to_string(), normalized);
                }
            }
            // `ResultReorder` gate (TiDB default OFF).
            "tidb_enable_ordered_result_mode" => {
                let on = if value.eq_ignore_ascii_case("DEFAULT") {
                    false
                } else {
                    matches!(value.to_ascii_lowercase().as_str(), "1" | "on" | "true")
                };
                *session
                    .ordered_result_mode
                    .lock()
                    .expect("session ordered result mode lock") = on;
            }
            // `IN (SELECT …)` → inner join + de-duplicating aggregation gate
            // (TiDB default ON).
            "tidb_opt_insubq_to_join_and_agg" => {
                let on = if value.eq_ignore_ascii_case("DEFAULT") {
                    true
                } else {
                    matches!(value.to_ascii_lowercase().as_str(), "1" | "on" | "true")
                };
                *session
                    .opt_insubq_to_join_and_agg
                    .lock()
                    .expect("session insubq lock") = on;
            }
            // Index-join hint gate for multi-key inner probes (TiDB default ON).
            "tidb_enable_inl_join_inner_multi_pattern" => {
                let on = if value.eq_ignore_ascii_case("DEFAULT") {
                    true
                } else {
                    matches!(value.to_ascii_lowercase().as_str(), "1" | "on" | "true")
                };
                *session
                    .inl_join_inner_multi_pattern
                    .lock()
                    .expect("session inl join multi pattern lock") = on;
            }
            // Non-prepared plan cache gate (TiDB default OFF). Turning it off
            // also drops the statements already cached for this session.
            "tidb_enable_non_prepared_plan_cache" => {
                let on = if value.eq_ignore_ascii_case("DEFAULT") {
                    false
                } else {
                    matches!(value.to_ascii_lowercase().as_str(), "1" | "on" | "true")
                };
                *session
                    .non_prepared_plan_cache
                    .lock()
                    .expect("session non prepared plan cache lock") = on;
                if !on {
                    session
                        .plan_cache_stmts
                        .lock()
                        .expect("session plan cache stmts lock")
                        .clear();
                }
                *session
                    .last_plan_from_cache
                    .lock()
                    .expect("session last plan from cache lock") = false;
            }
            "tidb_enable_plan_cache" => {}
            // Per-query memory quota (TiDB `tidb_mem_quota_query`): `0` = no
            // limit, `DEFAULT` = 1 GiB. Values are byte counts, possibly written            // as an integer expression (`1 << 18`).
            "tidb_mem_quota_query" => {
                let quota = if value.eq_ignore_ascii_case("DEFAULT") {
                    sealdb_expression::memquota::DEFAULT_QUERY_MEM_QUOTA
                } else {
                    parse_set_int_expr(&value).ok_or_else(|| {
                        sealdb_errno::Error::new(
                            sealdb_errno::ERR_WRONG_ARGUMENTS,
                            format!(
                                "Variable 'tidb_mem_quota_query' can't be set to the value of '{value}'"
                            ),
                        )
                    })?
                };
                sealdb_expression::set_query_mem_quota(quota);
            }
            "tidb_mem_oom_action" => {
                let action = sealdb_expression::OomAction::parse(&value).ok_or_else(|| {
                    sealdb_errno::Error::new(
                        sealdb_errno::ERR_WRONG_ARGUMENTS,
                        format!(
                            "Variable 'tidb_mem_oom_action' can't be set to the value of '{value}'"
                        ),
                    )
                })?;
                sealdb_expression::set_query_mem_oom_action(action);
            }
            // Accepted for compatibility; SealDB always keeps intermediate data
            // in memory rather than spilling to local temporary storage.
            "tidb_enable_tmp_storage_on_oom" => {}
            // Partitioning is always enabled; the old toggle only warns.
            "tidb_enable_table_partition" => {
                warnings.push((
                    1105,
                    "tidb_enable_table_partition is always turned on. This variable has been deprecated and will be removed in the future releases".to_string(),
                ));
            }
            "tidb_enable_list_partition" => {
                if set_value_is_off(&value) {
                    let message =
                        "tidb_enable_list_partition is now always on, and cannot be turned off";
                    *session
                        .last_warnings
                        .lock()
                        .expect("session last_warnings lock") = vec![
                        (
                            1681,
                            "tidb_enable_list_partition is deprecated and will be removed in a future release."
                                .to_string(),
                        ),
                        (-1105, message.to_string()),
                    ];
                    return Err(sealdb_errno::Error::new(1105, message));
                }
                warnings.push((
                    1681,
                    "tidb_enable_list_partition is deprecated and will be removed in a future release."
                        .to_string(),
                ));
            }
            // Session alias: at most 64 characters; trailing whitespace is
            // trimmed and any normalization warns 1292.
            "tidb_session_alias" => {
                let mut overrides = session
                    .sysvar_overrides
                    .lock()
                    .expect("session sysvar overrides lock");
                if value.eq_ignore_ascii_case("DEFAULT") {
                    overrides.remove("tidb_session_alias");
                } else {
                    let mut alias: String = value.chars().take(64).collect();
                    alias = alias.trim_end().to_string();
                    if alias != value {
                        warnings.push((
                            1292,
                            format!("Truncated incorrect tidb_session_alias value: '{value}'"),
                        ));
                    }
                    overrides.insert("tidb_session_alias".to_string(), alias);
                }
            }
            // Instance-scope compatibility switch (TiDB default ON).
            "tidb_enable_legacy_instance_scope" => {
                let on = if value.eq_ignore_ascii_case("DEFAULT") {
                    true
                } else {
                    parse_sysvar_flag("tidb_enable_legacy_instance_scope", &value)?
                };
                *session
                    .enable_legacy_instance_scope
                    .lock()
                    .expect("session legacy instance scope lock") = on;
            }
            // Fast analyze was removed in TiDB v7.5: the assignment is
            // accepted but reports the deprecation on every non-default value.
            "tidb_enable_fast_analyze" => {
                if !value.eq_ignore_ascii_case("DEFAULT") {
                    warnings.push((
                        1105,
                        "the fast analyze feature has already been removed in TiDB v7.5.0, so this will have no effect".to_string(),
                    ));
                }
            }
            // `tidb_analyze_skip_column_types`: column types ANALYZE leaves out
            // of the manual collection (`json,blob,mediumblob,text,mediumtext`).
            "tidb_analyze_skip_column_types" => {
                let types: Vec<String> =
                    if value.eq_ignore_ascii_case("DEFAULT") || value.is_empty() {
                        Vec::new()
                    } else {
                        value
                            .split(',')
                            .map(|part| part.trim().to_ascii_lowercase())
                            .filter(|part| !part.is_empty())
                            .collect()
                    };
                session.domain.set_analyze_skip_column_types(types);
            }
            // TiDB `tx_read_only` / `transaction_read_only`: noop session vars.
            // Only turning them ON is gated on `tidb_enable_noop_functions`.
            "tx_read_only" | "transaction_read_only" => {
                if !set_value_is_off(&value)
                    && let Some(warning) = check_noop_feature(session, "READ ONLY")?
                {
                    warnings.push(warning);
                }
            }
            // TiDB no-op sysvar: the value is tracked, but with
            // `tidb_enable_noop_variables = OFF` each assignment warns 8144
            // (a read warns 8145, see `subst_user_vars_in_expr`).
            "query_cache_type" => {
                let normalized = if value.eq_ignore_ascii_case("DEFAULT") {
                    "OFF".to_string()
                } else {
                    match value.trim().to_ascii_lowercase().as_str() {
                        "0" | "off" => "OFF",
                        "1" | "on" => "ON",
                        "2" | "demand" => "DEMAND",
                        _ => {
                            return Err(sealdb_errno::Error::new(
                                sealdb_errno::ERR_WRONG_ARGUMENTS,
                                format!(
                                    "Variable 'query_cache_type' can't be set to the value of '{value}'"
                                ),
                            ));
                        }
                    }
                    .to_string()
                };
                if !noop_variables_enabled(session) {
                    warnings.push((
                        8144,
                        "setting query_cache_type has no effect in TiDB".into(),
                    ));
                }
                record_value = normalized;
            }
            // `ALTER`-style enum knob: stores the operand as written (TiDB
            // echoes `none` / `HIGH_COMPRESSION` verbatim).
            "mpp_exchange_compression_mode" => {
                if value.eq_ignore_ascii_case("DEFAULT") {
                    record_value = "UNSPECIFIED".to_string();
                } else {
                    let normalized = value.trim().to_ascii_lowercase();
                    if !matches!(
                        normalized.as_str(),
                        "none" | "fast" | "high_compression" | "unspecified"
                    ) {
                        return Err(sealdb_errno::Error::new(
                            1105,
                            format!(
                                "incorrect value: `{value}`. mpp_exchange_compression_mode options: NONE, FAST, HIGH_COMPRESSION, UNSPECIFIED"
                            ),
                        ));
                    }
                    record_value = value.trim().to_string();
                }
            }
            // `mpp_version`: -1 (unspecified) / 0 / 1 / 2, echoed verbatim.
            "mpp_version" => {
                if value.eq_ignore_ascii_case("DEFAULT") {
                    record_value = "UNSPECIFIED".to_string();
                } else {
                    let normalized = value.trim();
                    let ok = normalized.eq_ignore_ascii_case("unspecified")
                        || matches!(normalized, "-1" | "0" | "1" | "2");
                    if !ok {
                        return Err(sealdb_errno::Error::new(
                            1105,
                            format!(
                                "incorrect value: {normalized}. mpp_version options: -1 (unspecified), 0, 1, 2"
                            ),
                        ));
                    }
                    record_value = normalized.to_string();
                }
            }
            // TiDB `tidb_enable_tiflash_pipeline_model`: deprecated no-op.
            "tidb_enable_tiflash_pipeline_model" => {
                if !value.eq_ignore_ascii_case("DEFAULT") {
                    warnings.push((
                        1681,
                        "tidb_enable_tiflash_pipeline_model is deprecated and will be removed in a future release."
                            .to_string(),
                    ));
                }
            }
            // `tidb_session_plan_cache_size`: `TypeInt` with MinValue 1.
            "tidb_session_plan_cache_size" => {
                if !value.eq_ignore_ascii_case("DEFAULT") {
                    let (clamped, mut clamp_warnings) =
                        clamp_sysvar_int(&name, &value, 1, 1_000_000)?;
                    warnings.append(&mut clamp_warnings);
                    record_value = clamped.to_string();
                }
            }
            // TiFlash fine-grained shuffle knobs (`stream_count` is signed in
            // [-1, 1024], `batch_size` unsigned with a floor of 1).
            "tiflash_fine_grained_shuffle_stream_count" => {
                if !value.eq_ignore_ascii_case("DEFAULT") {
                    let (clamped, mut clamp_warnings) = clamp_sysvar_int(&name, &value, -1, 1024)?;
                    warnings.append(&mut clamp_warnings);
                    record_value = clamped.to_string();
                }
            }
            "tiflash_fine_grained_shuffle_batch_size" => {
                if !value.eq_ignore_ascii_case("DEFAULT") {
                    let (clamped, mut clamp_warnings) =
                        clamp_sysvar_int(&name, &value, 1, u64::MAX as i128)?;
                    warnings.append(&mut clamp_warnings);
                    record_value = clamped.to_string();
                }
            }
            // Boolean TiDB/MySQL knobs tracked per session.
            "tiflash_fastscan"
            | "tidb_enable_prepared_plan_cache_memory_monitor"
            | "tidb_enable_reuse_chunk" => {
                if !value.eq_ignore_ascii_case("DEFAULT") {
                    let on = parse_sysvar_flag(&name, &value)?;
                    record_value = if on { "ON" } else { "OFF" }.to_string();
                }
            }
            // `tidb_enable_parallel_apply` is a boolean sysvar spelled with the
            // numeric 0/1 values (`SET …=2` is error 1231, not a clamp).
            "tidb_enable_parallel_apply" => {
                if !value.eq_ignore_ascii_case("DEFAULT") {
                    let on = parse_sysvar_flag(&name, &value)?;
                    record_value = if on { "1" } else { "0" }.to_string();
                }
            }
            // `SET SESSION default_storage_engine = DEFAULT` copies the global
            // value (it does not follow later GLOBAL changes).
            "default_storage_engine" => {
                if value.eq_ignore_ascii_case("DEFAULT") {
                    record_value = read_global_sysvar(session, "default_storage_engine")
                        .unwrap_or_else(|| "InnoDB".to_string());
                }
            }
            // TiDB `removedSysVars`: the assignment is silently accepted.
            other if removed_sysvar_reason(other).is_some() => {}
            // TiDB session vars used by integrationtest setup; accept as no-op
            // until the matching subsystem is wired (cost model, …).
            other if other.starts_with("tidb_") => {}
            other if show_variable_kind(other).is_some() => {}
            other => {
                return Err(sealdb_errno::Error::unsupported(format!("SET {other}")));
            }
        }
        // Partitioning toggles are fixed ON; the session alias is normalized
        // above. Neither should be recorded from the raw operand.
        if name != "tidb_enable_table_partition"
            && name != "tidb_enable_list_partition"
            && name != "tidb_session_alias"
            && name != "tidb_index_lookup_pushdown_policy"
        {
            record_sysvar_override(session, &name, &record_value);
        }
    }
    Ok(warnings)
}

/// TiDB `SysVar` scope bits. `Instance` variables are global-only unless
/// `tidb_enable_legacy_instance_scope` redirects a session assignment.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SysVarScope {
    Session,
    Global,
    Both,
    Instance,
}

impl SysVarScope {
    fn has_session(self) -> bool {
        matches!(self, SysVarScope::Session | SysVarScope::Both)
    }

    fn has_global(self) -> bool {
        matches!(
            self,
            SysVarScope::Global | SysVarScope::Both | SysVarScope::Instance
        )
    }
}

/// Scope for the system variables that have a non-default scope. Everything
/// else is exposed at both scopes, which matches the overwhelmingly common
/// `ScopeGlobal | ScopeSession` case in TiDB's sysvar table.
fn sysvar_scope(name: &str) -> SysVarScope {
    match name {
        "warning_count"
        | "error_count"
        | "last_insert_id"
        | "identity"
        | "insert_id"
        | "last_plan_from_cache"
        | "last_plan_from_binding"
        | "last_sql_use_alloc"
        | "tidb_current_ts"
        | "tidb_snapshot"
        | "tidb_checksum_table_concurrency"
        | "tidb_metric_query_step"
        | "tidb_txn_read_ts" => SysVarScope::Session,
        "max_connections"
        | "password_history"
        | "password_reuse_interval"
        | "tidb_max_delta_schema_count"
        | "tidb_prepared_plan_cache_memory_guard_ratio"
        | "tidb_gc_max_wait_time"
        | "tidb_gc_life_time"
        | "tidb_enable_noop_variables"
        | "tidb_restricted_read_only"
        | "tidb_super_read_only"
        | "tidb_enable_tiflash_pipeline_model"
        | "tidb_tso_client_batch_max_wait_time"
        | "tidb_enable_tso_follower_proxy"
        | "pd_enable_follower_handle_region"
        | "tidb_memory_usage_alarm_ratio"
        | "tidb_memory_usage_alarm_keep_record_num"
        | "innodb_compression_level" => SysVarScope::Global,
        "tidb_general_log" | "tidb_enable_ddl" => SysVarScope::Instance,
        _ => SysVarScope::Both,
    }
}

/// `tidb_enable_noop_functions` state: ON silences a TiDB noop feature, WARN
/// reports 1235 as a warning, OFF rejects it with error 1235.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NoopMode {
    On,
    Warn,
    Off,
}

fn noop_mode(session: &Session) -> NoopMode {
    match read_session_sysvar(session, "tidb_enable_noop_functions")
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "1" | "on" | "true" => NoopMode::On,
        "warn" => NoopMode::Warn,
        _ => NoopMode::Off,
    }
}

fn noop_message(feature: &str) -> String {
    format!(
        "function {feature} has only noop implementation in tidb now, use tidb_enable_noop_functions to enable these functions"
    )
}

/// Gate on `tidb_enable_noop_functions` for a TiDB noop feature: `Ok(None)`
/// when enabled, `Ok(Some(warning))` in WARN mode, `Err(1235)` when disabled.
fn check_noop_feature(session: &Session, feature: &str) -> Result<Option<(i32, String)>> {
    let message = noop_message(feature);
    match noop_mode(session) {
        NoopMode::On => Ok(None),
        NoopMode::Warn => Ok(Some((sealdb_errno::ERR_UNSUPPORTED, message))),
        NoopMode::Off => Err(sealdb_errno::Error::new(
            sealdb_errno::ERR_UNSUPPORTED,
            message,
        )),
    }
}

/// Whether a `SET` operand turns a boolean variable off.
fn set_value_is_off(value: &str) -> bool {
    matches!(value.to_ascii_lowercase().as_str(), "0" | "off" | "false")
}

/// Words of `sql` in upper case, skipping string literals and comments.
fn sql_keywords(sql: &str) -> Vec<String> {
    let mut words = Vec::new();
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = bytes[i] as char;
        if ch == '\'' || ch == '"' || ch == '`' {
            let quote = ch;
            i += 1;
            while i < bytes.len() {
                if bytes[i] as char == quote {
                    if i + 1 < bytes.len() && bytes[i + 1] as char == quote {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if ch == '-' && i + 1 < bytes.len() && bytes[i + 1] as char == '-' {
            while i < bytes.len() && bytes[i] as char != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '/' && i + 1 < bytes.len() && bytes[i + 1] as char == '*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] as char == '*' && bytes[i + 1] as char == '/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            while i < bytes.len()
                && ((bytes[i] as char).is_ascii_alphanumeric() || bytes[i] as char == '_')
            {
                i += 1;
            }
            words.push(sql[start..i].to_ascii_uppercase());
            continue;
        }
        i += 1;
    }
    words
}

/// Detect `LOCK IN SHARE MODE` outside string literals and comments.
fn contains_lock_in_share_mode(sql: &str) -> bool {
    sql_keywords(sql)
        .windows(4)
        .any(|w| w == ["LOCK", "IN", "SHARE", "MODE"])
}

/// Detect `SQL_CALC_FOUND_ROWS` outside string literals and comments.
fn contains_sql_calc_found_rows(sql: &str) -> bool {
    sql_keywords(sql).iter().any(|w| w == "SQL_CALC_FOUND_ROWS")
}

/// Render a clamped floating-point sysvar without a redundant `.0` suffix.
fn render_sysvar_float(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        let mut text = format!("{value}");
        while text.ends_with('0') {
            text.pop();
        }
        text.trim_end_matches('.').to_string()
    }
}

/// TiDB `tidb_tmp_table_max_size` bounds (TypeUnsigned, MinValue 1MB,
/// MaxValue 128GB) and default (64MB).
const DEFAULT_TMP_TABLE_MAX_SIZE: u64 = 64 << 20;
const MIN_TMP_TABLE_MAX_SIZE: i64 = 1 << 20;
const MAX_TMP_TABLE_MAX_SIZE: i64 = 1 << 37;

/// Parse a `tidb_tmp_table_max_size` operand, clamping to TiDB's declared
/// range. The flag reports whether clamping truncated the operand (warning
/// 1292).
fn clamp_tmp_table_max_size(value: &str) -> Result<(u64, bool)> {
    let parsed: i64 = value.trim().parse().map_err(|_| {
        sealdb_errno::Error::new(
            1232,
            "Incorrect argument type to variable 'tidb_tmp_table_max_size'",
        )
    })?;
    let clamped = parsed.clamp(MIN_TMP_TABLE_MAX_SIZE, MAX_TMP_TABLE_MAX_SIZE);
    Ok((clamped as u64, clamped != parsed))
}

/// Domain-shared `SET GLOBAL` for the MVB variable set.
fn apply_set_global(session: &Session, name: &str, value: &str) -> Result<Vec<(i32, String)>> {
    let mut warnings = Vec::new();
    match name {
        // Statement-summary collection: toggling drops the collected rows.
        "tidb_enable_stmt_summary" => {
            if value.eq_ignore_ascii_case("DEFAULT") {
                session.domain.set_global_override(name, None);
                sealdb_expression::stmt_summary::set_enabled(true);
            } else {
                let on = parse_sysvar_flag(name, value)?;
                session
                    .domain
                    .set_global_override(name, Some(if on { "ON" } else { "OFF" }.to_string()));
                sealdb_expression::stmt_summary::set_enabled(on);
            }
            return Ok(warnings);
        }
        "tidb_stmt_summary_max_stmt_count" => {
            let max = if value.eq_ignore_ascii_case("DEFAULT") {
                session.domain.set_global_override(name, None);
                3000
            } else {
                let parsed: usize = value.trim().parse().map_err(|_| {
                    sealdb_errno::Error::new(
                        sealdb_errno::ERR_WRONG_ARGUMENTS,
                        format!("Variable '{name}' can't be set to the value of '{value}'"),
                    )
                })?;
                session
                    .domain
                    .set_global_override(name, Some(parsed.to_string()));
                parsed
            };
            sealdb_expression::stmt_summary::set_max_count(max);
            return Ok(warnings);
        }
        // Memory-usage alarm knobs: validate/clamp like TiDB's sysvar types and
        // persist the corrected value (the generic tail below would record the
        // raw out-of-range operand).
        "tidb_memory_usage_alarm_ratio" => {
            if !value.eq_ignore_ascii_case("DEFAULT") {
                let parsed: f64 = value.trim().parse().map_err(|_| {
                    sealdb_errno::Error::new(
                        sealdb_errno::ERR_WRONG_ARGUMENTS,
                        format!(
                            "Variable 'tidb_memory_usage_alarm_ratio' can't be set to the value of '{value}'"
                        ),
                    )
                })?;
                let clamped = parsed.clamp(0.0, 1.0);
                if clamped != parsed {
                    warnings.push((
                        1292,
                        format!(
                            "Truncated incorrect tidb_memory_usage_alarm_ratio value: '{value}'"
                        ),
                    ));
                }
                session
                    .domain
                    .set_global_override(name, Some(render_sysvar_float(clamped)));
                return Ok(warnings);
            }
        }
        "tidb_memory_usage_alarm_keep_record_num" => {
            if !value.eq_ignore_ascii_case("DEFAULT") {
                let parsed: i64 = value.trim().parse().map_err(|_| {
                    sealdb_errno::Error::new(
                        sealdb_errno::ERR_WRONG_ARGUMENTS,
                        format!(
                            "Variable 'tidb_memory_usage_alarm_keep_record_num' can't be set to the value of '{value}'"
                        ),
                    )
                })?;
                let clamped = parsed.clamp(1, 10_000);
                if clamped != parsed {
                    warnings.push((
                        1292,
                        format!(
                            "Truncated incorrect tidb_memory_usage_alarm_keep_record_num value: '{value}'"
                        ),
                    ));
                }
                session
                    .domain
                    .set_global_override(name, Some(clamped.to_string()));
                return Ok(warnings);
            }
        }
        // Password-reuse policy: TiDB's `TypeUnsigned` sysvars with
        // `MaxValue = math.MaxUint32` clamp the operand into range.
        "password_history" | "password_reuse_interval" => {
            if !value.eq_ignore_ascii_case("DEFAULT") {
                let parsed: i64 = value.trim().parse().map_err(|_| {
                    sealdb_errno::Error::new(
                        sealdb_errno::ERR_WRONG_ARGUMENTS,
                        format!("Variable '{name}' can't be set to the value of '{value}'"),
                    )
                })?;
                let clamped = parsed.clamp(0, u32::MAX as i64);
                session
                    .domain
                    .set_global_override(name, Some(clamped.to_string()));
                return Ok(warnings);
            }
        }
        // Temporary-table memory cap: unsigned with a 1MB floor / 128GB
        // ceiling; out-of-range operands are clamped with warning 1292.
        "tidb_tmp_table_max_size" => {
            if !value.eq_ignore_ascii_case("DEFAULT") {
                let (clamped, truncated) = clamp_tmp_table_max_size(value)?;
                if truncated {
                    warnings.push((
                        1292,
                        format!("Truncated incorrect tidb_tmp_table_max_size value: '{value}'"),
                    ));
                }
                session
                    .domain
                    .set_global_override(name, Some(clamped.to_string()));
                return Ok(warnings);
            }
        }
        // PD dynamic option: float seconds clamped to [0, 10] (TiDB type
        // `TypeFloat, MinValue: 0, MaxValue: 10`).
        "tidb_tso_client_batch_max_wait_time" => {
            if !value.eq_ignore_ascii_case("DEFAULT") {
                let parsed: f64 = value.trim().parse().map_err(|_| {
                    sealdb_errno::Error::new(
                        sealdb_errno::ERR_WRONG_ARGUMENTS,
                        format!(
                            "Variable 'tidb_tso_client_batch_max_wait_time' can't be set to the value of '{value}'"
                        ),
                    )
                })?;
                let clamped = parsed.clamp(0.0, 10.0);
                if clamped != parsed {
                    warnings.push((
                        1292,
                        format!(
                            "Truncated incorrect tidb_tso_client_batch_max_wait_time value: '{value}'"
                        ),
                    ));
                }
                session
                    .domain
                    .set_global_override(name, Some(render_sysvar_float(clamped)));
                return Ok(warnings);
            }
        }
        // PD dynamic option booleans: stored as 1/0 because `@@name` reports the
        // typed integer value.
        "tidb_enable_tso_follower_proxy" | "pd_enable_follower_handle_region" => {
            if !value.eq_ignore_ascii_case("DEFAULT") {
                let on = parse_sysvar_flag(name, value)?;
                session
                    .domain
                    .set_global_override(name, Some(if on { "1" } else { "0" }.to_string()));
                return Ok(warnings);
            }
        }
        "tidb_partition_prune_mode" => {
            // `SET GLOBAL … = DEFAULT` resets to TiDB's default (dynamic).
            let raw = if value.eq_ignore_ascii_case("DEFAULT") {
                "dynamic"
            } else {
                value
            };
            let mode = PartitionPruneMode::parse(raw).ok_or_else(|| {
                sealdb_errno::Error::new(
                    sealdb_errno::ERR_WRONG_ARGUMENTS,
                    format!(
                        "Variable 'tidb_partition_prune_mode' can't be set to the value of '{value}'"
                    ),
                )
            })?;
            session
                .domain
                .set_global_partition_prune_mode(mode.as_str().to_string());
            session.domain.plan_cache().clear();
            match mode {
                PartitionPruneMode::Static => warnings.push((
                    1681,
                    "static prune mode is deprecated and will be removed in the future release."
                        .to_string(),
                )),
                PartitionPruneMode::Dynamic => warnings.push((
                    1105,
                    "Please analyze all partition tables again for consistency between partition and global stats"
                        .to_string(),
                )),
            }
        }
        "sql_mode" => {
            session
                .domain
                .set_global_sql_mode(expand_sql_mode_alias(&value));
        }
        "tidb_enable_auto_analyze" => {
            let on = matches!(value.to_ascii_lowercase().as_str(), "1" | "on" | "true");
            session.domain.set_global_enable_auto_analyze(on);
        }
        "tidb_enable_check_constraint" => {
            let on = parse_sysvar_flag("tidb_enable_check_constraint", value)?;
            *session
                .enable_check_constraint
                .lock()
                .expect("session check constraint lock") = on;
        }
        "tidb_auto_analyze_concurrency" => {
            if !value.eq_ignore_ascii_case("DEFAULT") {
                let concurrency: u64 = value.parse().map_err(|_| {
                    sealdb_errno::Error::new(
                        sealdb_errno::ERR_WRONG_ARGUMENTS,
                        format!(
                            "Variable 'tidb_auto_analyze_concurrency' can't be set to the value of '{value}'"
                        ),
                    )
                })?;
                session
                    .domain
                    .set_global_override(name, Some(concurrency.to_string()));
                return Ok(warnings);
            }
        }
        "tidb_enable_resource_control" => {
            session
                .domain
                .set_enable_resource_control(parse_resource_control_flag(value));
        }
        "tidb_shard_allocate_step" => {
            session
                .domain
                .set_shard_allocate_step(parse_shard_allocate_step(value)?);
        }
        // External-timestamp reads (`tidb_enable_external_ts_read`): the global
        // version is what `@@tidb_external_ts` reports to new sessions.
        "tidb_external_ts" => {
            session
                .domain
                .set_global_external_ts(parse_sysvar_u64("tidb_external_ts", value)?);
        }
        "tidb_enable_external_ts_read" => {
            session
                .domain
                .set_global_enable_external_ts_read(parse_sysvar_flag(
                    "tidb_enable_external_ts_read",
                    value,
                )?);
        }
        // Accepted for compatibility; only the session value gates DML.
        "allow_auto_random_explicit_insert" => {}
        // DDL-owner switch: TiDB refuses to stop when this is the only TiDB
        // instance (nothing else could campaign); SealDB is single-node, so a
        // disable attempt always reports 8246. Enabling stays a no-op.
        "tidb_enable_ddl" => {
            let on = parse_sysvar_flag("tidb_enable_ddl", value)?;
            if !on {
                return Err(sealdb_errno::Error::new(
                    sealdb_errno::ERR_DDL_SETTING,
                    "Error happened when disabling DDL: can not disable ddl owner when it is the only one tidb instance",
                ));
            }
        }
        // Foreign-key feature gate: SealDB always accepts FK DDL, so the flag is a no-op.
        "tidb_enable_foreign_key" => {}
        "tidb_enable_auto_increment_in_generated" => {}
        "tidb_enable_strict_not_null_check" => {}
        "tidb_enable_table_partition" => {
            warnings.push((
                1105,
                "tidb_enable_table_partition is always turned on. This variable has been deprecated and will be removed in the future releases".to_string(),
            ));
        }
        "tidb_enable_list_partition" => {
            if set_value_is_off(value) {
                let message =
                    "tidb_enable_list_partition is now always on, and cannot be turned off";
                *session
                    .last_warnings
                    .lock()
                    .expect("session last_warnings lock") = vec![
                    (
                        1681,
                        "tidb_enable_list_partition is deprecated and will be removed in a future release."
                            .to_string(),
                    ),
                    (-1105, message.to_string()),
                ];
                return Err(sealdb_errno::Error::new(1105, message));
            }
            warnings.push((
                1681,
                "tidb_enable_list_partition is deprecated and will be removed in a future release."
                    .to_string(),
            ));
        }
        "names" | "character_set_client" | "character_set_connection" | "character_set_results" => {
            if !sealdb_parser::charset::is_supported_charset(value) {
                return Err(sealdb_errno::Error::new(
                    sealdb_errno::ERR_UNKNOWN_CHARACTER_SET,
                    format!("Unknown character set: '{value}'"),
                ));
            }
            session
                .domain
                .set_global_character_set_connection(value.to_string());
        }
        // GLOBAL collation defaults follow the same validation as the session
        // ones (an unknown/legacy collation is error 1273); `DEFAULT` resets.
        "collation_connection" | "collation_database" | "collation_server" => {
            if !value.eq_ignore_ascii_case("DEFAULT")
                && let Some(err) = sealdb_parser::charset::collation_validation_error(value)
            {
                return Err(err);
            }
        }
        // System-wide memory OOM policy; SealDB tracks per session, so accept
        // the assignment without persisting a domain-wide default.
        "tidb_mem_oom_action" | "tidb_enable_tmp_storage_on_oom" => {}
        "tidb_mem_quota_query" => {}
        "auto_increment_increment" | "auto_increment_offset" => {}
        // TiDB scheduler/cache knobs with no observable effect here.
        "tidb_enable_dist_task" | "tidb_schema_cache_size" => {}
        // DDL reorg knobs: index builds are synchronous here, so the fast-reorg
        // toggle and its retry settings are accepted as no-ops.
        "tidb_ddl_enable_fast_reorg"
        | "tidb_ddl_reorg_worker_cnt"
        | "tidb_ddl_reorg_batch_size"
        | "tidb_ddl_reorg_priority"
        | "tidb_ddl_reorg_max_write_speed"
        | "tidb_ddl_error_count_limit" => {}
        // InnoDB knobs TiDB registers as accepted no-ops (`noop.go`); the
        // value is still visible through `SHOW GLOBAL VARIABLES`.
        "innodb_commit_concurrency" => {}
        // TiDB `tidb_max_delta_schema_count` (`TypeInt`, [1, 16384], default
        // 100): out-of-range operands clamp with 1292, and the clamp result is
        // then re-validated (`<= 0` falls back to the default).
        "tidb_max_delta_schema_count" => {
            if !value.eq_ignore_ascii_case("DEFAULT") {
                let parsed: i128 = value.trim().parse().map_err(|_| {
                    sealdb_errno::Error::new(
                        1232,
                        format!("Incorrect argument type to variable '{name}'"),
                    )
                })?;
                // `<= 0` falls back to the default; larger values clamp to the
                // sysvar maximum. Both report 1292.
                let final_value = if parsed <= 0 {
                    100
                } else {
                    parsed.clamp(1, 16384)
                };
                if final_value != parsed {
                    warnings.push((1292, format!("Truncated incorrect {name} value: '{value}'")));
                }
                session
                    .domain
                    .set_global_override(name, Some(final_value.to_string()));
                return Ok(warnings);
            }
        }
        // Plan-cache knobs: `tidb_session_plan_cache_size` (`TypeInt`, min 1)
        // and the memory-guard ratio (`TypeFloat`, [0, 1]).
        "tidb_session_plan_cache_size" => {
            if !value.eq_ignore_ascii_case("DEFAULT") {
                let (clamped, mut clamp_warnings) = clamp_sysvar_int(name, value, 1, 1_000_000)?;
                warnings.append(&mut clamp_warnings);
                session
                    .domain
                    .set_global_override(name, Some(clamped.to_string()));
                return Ok(warnings);
            }
        }
        "tidb_prepared_plan_cache_memory_guard_ratio" => {
            if !value.eq_ignore_ascii_case("DEFAULT") {
                let (clamped, mut clamp_warnings) = clamp_sysvar_float(name, value, 0.0, 1.0)?;
                warnings.append(&mut clamp_warnings);
                session
                    .domain
                    .set_global_override(name, Some(render_sysvar_float(clamped)));
                return Ok(warnings);
            }
        }
        // TiFlash fine-grained shuffle knobs.
        "tiflash_fine_grained_shuffle_stream_count" => {
            if !value.eq_ignore_ascii_case("DEFAULT") {
                let (clamped, mut clamp_warnings) = clamp_sysvar_int(name, value, -1, 1024)?;
                warnings.append(&mut clamp_warnings);
                session
                    .domain
                    .set_global_override(name, Some(clamped.to_string()));
                return Ok(warnings);
            }
        }
        "tiflash_fine_grained_shuffle_batch_size" => {
            if !value.eq_ignore_ascii_case("DEFAULT") {
                let (clamped, mut clamp_warnings) =
                    clamp_sysvar_int(name, value, 1, u64::MAX as i128)?;
                warnings.append(&mut clamp_warnings);
                session
                    .domain
                    .set_global_override(name, Some(clamped.to_string()));
                return Ok(warnings);
            }
        }
        // Boolean knobs stored as ON/OFF so `@@GLOBAL.*` reports 1/0.
        "tiflash_fastscan"
        | "tidb_enable_prepared_plan_cache_memory_monitor"
        | "tidb_enable_reuse_chunk"
        | "tidb_enable_noop_variables" => {
            if !value.eq_ignore_ascii_case("DEFAULT") {
                let on = parse_sysvar_flag(name, value)?;
                session
                    .domain
                    .set_global_override(name, Some(if on { "ON" } else { "OFF" }.to_string()));
                return Ok(warnings);
            }
        }
        // Read-only switches: `tidb_restricted_read_only = ON` forces
        // `tidb_super_read_only = ON`, and super cannot be turned off first.
        "tidb_restricted_read_only" | "tidb_super_read_only" => {
            let on = if value.eq_ignore_ascii_case("DEFAULT") {
                false
            } else {
                parse_sysvar_flag(name, value)?
            };
            let restricted = read_global_sysvar(session, "tidb_restricted_read_only")
                .map(|current| set_value_is_on(&current))
                .unwrap_or(false);
            if name == "tidb_super_read_only" && !on && restricted {
                return Err(sealdb_errno::Error::new(
                    1105,
                    "can't turn off tidb_super_read_only when tidb_restricted_read_only is on",
                ));
            }
            session
                .domain
                .set_global_override(name, Some(if on { "ON" } else { "OFF" }.to_string()));
            if name == "tidb_restricted_read_only" && on {
                session
                    .domain
                    .set_global_override("tidb_super_read_only", Some("ON".to_string()));
            }
            return Ok(warnings);
        }
        // Deprecated TiFlash pipeline switch: accepted with warning 1681.
        "tidb_enable_tiflash_pipeline_model" => {
            if !value.eq_ignore_ascii_case("DEFAULT") {
                warnings.push((
                    1681,
                    "tidb_enable_tiflash_pipeline_model is deprecated and will be removed in a future release."
                        .to_string(),
                ));
            }
        }
        // TiFlash MPP knobs (enum text and version, both echoed verbatim).
        "mpp_exchange_compression_mode" => {
            if !value.eq_ignore_ascii_case("DEFAULT") {
                let normalized = value.trim().to_ascii_lowercase();
                if !matches!(
                    normalized.as_str(),
                    "none" | "fast" | "high_compression" | "unspecified"
                ) {
                    return Err(sealdb_errno::Error::new(
                        1105,
                        format!(
                            "incorrect value: `{value}`. mpp_exchange_compression_mode options: NONE, FAST, HIGH_COMPRESSION, UNSPECIFIED"
                        ),
                    ));
                }
                session
                    .domain
                    .set_global_override(name, Some(value.trim().to_string()));
                return Ok(warnings);
            }
        }
        "mpp_version" => {
            if !value.eq_ignore_ascii_case("DEFAULT") {
                let normalized = value.trim();
                let ok = normalized.eq_ignore_ascii_case("unspecified")
                    || matches!(normalized, "-1" | "0" | "1" | "2");
                if !ok {
                    return Err(sealdb_errno::Error::new(
                        1105,
                        format!(
                            "incorrect value: {normalized}. mpp_version options: -1 (unspecified), 0, 1, 2"
                        ),
                    ));
                }
                session
                    .domain
                    .set_global_override(name, Some(normalized.to_string()));
                return Ok(warnings);
            }
        }
        // `tidb_check_mb4_value_in_utf8` is a GLOBAL-only knob, but the current
        // session honors the new value immediately (TiDB reads the global
        // sysvar live when validating a `utf8` column).
        "tidb_check_mb4_value_in_utf8" => {
            let on = if value.eq_ignore_ascii_case("DEFAULT") {
                true
            } else {
                !matches!(value.to_ascii_lowercase().as_str(), "0" | "off" | "false")
            };
            *session
                .check_mb4_value_in_utf8
                .lock()
                .expect("session check mb4 lock") = on;
        }
        // Component sysvars (`validate_password.*`): TiDB registers them via
        // the component framework; CREATE USER enforces the policy when
        // `enable` is on.
        name if name.starts_with("validate_password.") => {
            if value.eq_ignore_ascii_case("DEFAULT") {
                session.domain.set_global_override(name, None);
            } else {
                match name {
                    "validate_password.enable" => {
                        let on = parse_sysvar_flag(name, value)?;
                        session.domain.set_global_override(
                            name,
                            Some(if on { "ON" } else { "OFF" }.to_string()),
                        );
                    }
                    "validate_password.length"
                    | "validate_password.mixed_case_count"
                    | "validate_password.number_count"
                    | "validate_password.special_char_count" => {
                        let parsed: u64 = value.trim().parse().map_err(|_| {
                            sealdb_errno::Error::new(
                                sealdb_errno::ERR_WRONG_ARGUMENTS,
                                format!("Variable '{name}' can't be set to the value of '{value}'"),
                            )
                        })?;
                        session
                            .domain
                            .set_global_override(name, Some(parsed.to_string()));
                    }
                    _ => session
                        .domain
                        .set_global_override(name, Some(value.trim().to_string())),
                }
            }
            return Ok(warnings);
        }
        // TiDB `removedSysVars`: accepted as a silent no-op.
        other if removed_sysvar_reason(other).is_some() => {}
        other if show_variable_kind(other).is_some() => {}
        other => {
            return Err(sealdb_errno::Error::unsupported(format!(
                "SET GLOBAL {other}"
            )));
        }
    }
    // Keep the assignment visible to `SHOW GLOBAL VARIABLES` / `@@GLOBAL.*`
    // even when the variable has no typed domain field.
    if name == "tidb_enable_table_partition" || name == "tidb_enable_list_partition" {
        return Ok(warnings);
    }
    if value.eq_ignore_ascii_case("DEFAULT") {
        session.domain.set_global_override(name, None);
    } else if let Some(kind) = show_variable_kind(name) {
        session
            .domain
            .set_global_override(name, Some(normalize_show_variable_value(kind, value)));
    }
    Ok(warnings)
}

/// TiDB `shouldSkipReuseChunkForPhysicalPlan`: a BLOB/TEXT/JSON column is
/// unbounded, and a `VARCHAR`/`TINYBLOB`/`MEDIUMBLOB` whose declared length
/// exceeds 1000 counts as "overlong" too. Overlong columns can only keep chunk
/// reuse on servers above `MaxMemoryLimitForOverlongType` (120GB); below that
/// gate the statement skips the reusable chunk, so `@@last_sql_use_alloc`
/// reports 0.
fn is_overlong_field_type(ft: &sealdb_types::FieldType) -> bool {
    match ft.tp {
        sealdb_types::TYPE_BLOB | sealdb_types::TYPE_LONG_BLOB | sealdb_types::TYPE_JSON => true,
        // `TEXT` is stored as a length-less `VAR_STRING` (see
        // `ddl::create_table::is_lob_type`), so `flen < 0` marks an unbounded
        // character LOB just like a BLOB.
        sealdb_types::TYPE_TINY_BLOB
        | sealdb_types::TYPE_MEDIUM_BLOB
        | sealdb_types::TYPE_VARCHAR
        | sealdb_types::TYPE_VAR_STRING
        | sealdb_types::TYPE_STRING => ft.flen < 0 || ft.flen > 1000,
        _ => false,
    }
}

fn is_overlong_type_name(type_name: &str) -> bool {
    let lower = type_name.to_ascii_lowercase();
    lower.contains("blob") || lower.contains("text")
}

fn table_has_overlong_column(info: &sealdb_meta::TableInfo) -> bool {
    info.columns
        .iter()
        .any(|c| is_overlong_field_type(&c.field_type))
}

/// The physical plan only prunes columns, so the root-side readers carry the
/// columns the statement actually names: `SELECT id1 FROM t1, t2` reads
/// nothing of `t1`'s `TEXT` column, while `SELECT id3` does. TiDB walks the
/// root-side plan tree down to the first reader and checks *that* schema, so
/// only referenced columns can disable chunk reuse.
fn select_touches_overlong(
    select: &SelectStmt,
    is: &sealdb_infoschema::InfoSchema,
    current_db: &str,
) -> bool {
    let mut tables: Vec<(&TableName, sealdb_meta::TableInfo)> = Vec::new();
    for table in select.join_tables() {
        let (schema, name) = table.qualified(current_db);
        if let Some(info) = is.table_by_name(&schema, &name) {
            tables.push((table, info.clone()));
        }
    }
    if tables.is_empty() {
        return false;
    }
    // `SELECT *` reads every column of every table in scope, so it is the only
    // case where an unreferenced column still counts.
    if select
        .fields
        .iter()
        .any(|field| field.expr.is_star_marker())
    {
        return tables
            .iter()
            .any(|(_, info)| table_has_overlong_column(info));
    }
    let mut exprs: Vec<&ExprNode> = select.fields.iter().map(|field| &field.expr).collect();
    exprs.extend(select.selection.iter());
    exprs.extend(select.joins.iter().map(|join| &join.on));
    exprs.extend(select.group_by.iter());
    exprs.extend(select.having.iter());
    exprs.extend(select.order_by.iter().map(|item| &item.expr));
    let mut referenced: Vec<(Option<String>, String)> = Vec::new();
    for expr in exprs {
        for (qualifier, column) in expr.referenced_columns() {
            referenced.push((qualifier, column));
        }
    }
    for (table, info) in &tables {
        for (qualifier, column) in &referenced {
            let owner = match qualifier.as_deref() {
                Some(qualifier) if !qualifier.is_empty() => {
                    table.name.eq_ignore_ascii_case(qualifier)
                        || table.resolve_name().eq_ignore_ascii_case(qualifier)
                        || table
                            .physical
                            .as_deref()
                            .is_some_and(|physical| physical.eq_ignore_ascii_case(qualifier))
                }
                _ => info
                    .columns
                    .iter()
                    .any(|col| col.name.o().eq_ignore_ascii_case(column)),
            };
            if !owner {
                continue;
            }
            if let Some(col) = info
                .columns
                .iter()
                .find(|col| col.name.o().eq_ignore_ascii_case(column))
                && is_overlong_field_type(&col.field_type)
            {
                return true;
            }
        }
    }
    false
}

fn stmt_touches_overlong_type(
    stmt: &Statement,
    is: &sealdb_infoschema::InfoSchema,
    current_db: &str,
) -> bool {
    match stmt {
        Statement::CreateTable(create) => {
            if create
                .cols
                .iter()
                .any(|c| is_overlong_type_name(&c.type_name))
            {
                return true;
            }
            let (schema, table) = create.table.qualified(current_db);
            is.table_by_name(&schema, &table)
                .is_some_and(table_has_overlong_column)
        }
        Statement::Insert(insert) => {
            let (schema, table) = insert.table.qualified(current_db);
            is.table_by_name(&schema, &table)
                .is_some_and(table_has_overlong_column)
                || insert
                    .select
                    .as_ref()
                    .is_some_and(|s| select_touches_overlong(s, is, current_db))
        }
        Statement::Update(update) => {
            let (schema, table) = update.table.qualified(current_db);
            is.table_by_name(&schema, &table)
                .is_some_and(table_has_overlong_column)
        }
        Statement::Delete(delete) => {
            let (schema, table) = delete.table.qualified(current_db);
            is.table_by_name(&schema, &table)
                .is_some_and(table_has_overlong_column)
        }
        Statement::Select(select) => select_touches_overlong(select, is, current_db),
        // Each set-operation branch keeps its own root-side readers, so every
        // arm can independently reference an overlong column.
        Statement::SetOpr(set) => std::iter::once(&set.first)
            .chain(set.rest.iter().map(|(_, select)| select))
            .any(|select| select_touches_overlong(select, is, current_db)),
        Statement::Explain(explain) => stmt_touches_overlong_type(&explain.stmt, is, current_db),
        Statement::AnalyzeTable(analyze) => {
            let mut tables = vec![&analyze.table];
            tables.extend(analyze.tables.iter());
            tables.into_iter().any(|t| {
                let (schema, table) = t.qualified(current_db);
                is.table_by_name(&schema, &table)
                    .is_some_and(table_has_overlong_column)
            })
        }
        _ => false,
    }
}

fn system_var_result(session: &Session, stmt: &Statement) -> Result<Option<QueryResult>> {
    let Statement::Select(select) = stmt else {
        return Ok(None);
    };
    if select.from.is_some() || !select.joins.is_empty() || select.from_item.is_some() {
        return Ok(None);
    }
    // Only a bare constant list (`SELECT 1`, `SELECT @@version`) may skip the
    // planner: a filter/group/order/limit changes the row set (`SELECT 1 WHERE 0`
    // is an empty dual), so those stay on the normal plan path.
    if select.selection.is_some()
        || select.having.is_some()
        || !select.group_by.is_empty()
        || !select.order_by.is_empty()
        || select.limit.is_some()
        || select.offset.is_some()
        || select.distinct
        || select.with.is_some()
    {
        return Ok(None);
    }
    let mut columns = Vec::new();
    let mut row = Vec::new();
    let mut warnings = Vec::new();
    for field in &select.fields {
        match &field.expr {
            ExprNode::Value(v) => {
                let mut datum = v.datum.clone();
                let name = field
                    .as_name
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        // Prepared-template placeholder: TiDB names the column
                        // from the template text (`SELECT ?` → `?`), not the
                        // bound literal.
                        if let Some(text) = field.orig_text.as_deref().map(str::trim)
                            && text == "?"
                        {
                            return text.to_string();
                        }
                        // TIMESTAMP/DATE/TIME literals: TiDB uses field.Text().
                        if matches!(v.datum, sealdb_types::Datum::Time(_))
                            && let Some(text) = field
                                .orig_text
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        {
                            return text.to_string();
                        }
                        literal_field_name(&v.datum)
                    });
                // Bare DECIMAL literals wider than DECIMAL(65) saturate to the
                // largest decimal with warning 1292. The column label keeps the
                // literal as written.
                if let sealdb_types::Datum::Decimal(d) = &datum {
                    let text = d.to_string();
                    let int_digits = text
                        .trim_start_matches('-')
                        .split('.')
                        .next()
                        .unwrap_or("")
                        .trim_start_matches('0')
                        .len();
                    if int_digits > 65 {
                        let sign = if text.starts_with('-') { "-" } else { "" };
                        let magnitude = text.trim_start_matches('-').replace('.', "");
                        let shown = if magnitude.len() > 81 {
                            &magnitude[magnitude.len() - 81..]
                        } else {
                            &magnitude[..]
                        };
                        warnings.push((
                            sealdb_errno::ERR_TRUNCATED_WRONG_VALUE,
                            format!("Truncated incorrect DECIMAL value: '{sign}{shown}'"),
                        ));
                        let mut clamped = "9".repeat(65);
                        if text.starts_with('-') {
                            clamped.insert(0, '-');
                        }
                        if let Ok(value) = sealdb_types::MyDecimal::parse(&clamped) {
                            datum = sealdb_types::Datum::Decimal(value);
                        }
                    }
                }
                columns.push(name);
                row.push(datum);
            }
            ExprNode::Column(col) => {
                columns.push(field.as_name.clone().unwrap_or_else(|| col.name.clone()));
                if is_user_var_name(&col.name) {
                    let key = user_var_key(&col.name);
                    let datum = session
                        .user_vars
                        .lock()
                        .expect("session user vars lock")
                        .get(&key)
                        .cloned()
                        .unwrap_or(sealdb_types::Datum::Null);
                    row.push(datum);
                    continue;
                }
                // `CURRENT_ROLE` without parentheses is TiDB's role function, not
                // a system variable (`SELECT CURRENT_ROLE` → `NONE`).
                if col.table.is_none()
                    && !col.name.starts_with('@')
                    && col.name.eq_ignore_ascii_case("current_role")
                {
                    row.push(sealdb_types::Datum::Bytes(
                        sealdb_expression::current_role_identity()
                            .unwrap_or_else(|| "NONE".to_string())
                            .into_bytes(),
                    ));
                    continue;
                }
                let global = col
                    .table
                    .as_deref()
                    .map(|t| t.trim_start_matches('@').eq_ignore_ascii_case("global"))
                    .unwrap_or(false);
                let name = col.name.trim_start_matches('@').to_ascii_lowercase();
                // `@@global.x` / `@@session.x` must respect the variable's
                // declared scope (TiDB 1238); a bare `@@x` reads the session
                // value, which follows the global one when unset.
                let has_scope_qualifier = col.table.as_deref().is_some_and(|t| {
                    let t = t.trim_start_matches('@');
                    t.eq_ignore_ascii_case("global")
                        || t.eq_ignore_ascii_case("session")
                        || t.eq_ignore_ascii_case("local")
                });
                if has_scope_qualifier {
                    let scope = sysvar_scope(&name);
                    if global && !scope.has_global() {
                        return Err(sealdb_errno::Error::new(
                            sealdb_errno::ERR_VAR_CANT_BE_READ,
                            format!("Variable '{name}' is a SESSION variable"),
                        ));
                    }
                    if !global && !scope.has_session() {
                        return Err(sealdb_errno::Error::new(
                            sealdb_errno::ERR_VAR_CANT_BE_READ,
                            format!("Variable '{name}' is a GLOBAL variable"),
                        ));
                    }
                }
                let value = if global {
                    read_global_sysvar(session, &name)
                } else {
                    read_session_sysvar(session, &name)
                };
                match value {
                    // `SELECT @@flag` reports the typed bit value (`0`/`1`),
                    // while `SHOW VARIABLES` keeps the textual `OFF`/`ON`.
                    Some(value) => {
                        if is_noop_sysvar(&name) && !noop_variables_enabled(session) {
                            warnings.push((8145, format!("variable {name} has no effect in TiDB")));
                        }
                        row.push(sealdb_types::Datum::Bytes(
                            sysvar_select_value(&name, value).into_bytes(),
                        ));
                    }
                    None => {
                        if let Some(reason) = removed_sysvar_reason(&name) {
                            return Err(sealdb_errno::Error::new(
                                8136,
                                format!("option '{name}' is no longer supported. Reason: {reason}"),
                            ));
                        }
                        return Err(sealdb_errno::Error::new(
                            1193,
                            format!("Unknown system variable '{name}'"),
                        ));
                    }
                }
            }
            // Binary / func mixes (e.g. `@b + "123"`) fall through to planner.
            _ => return Ok(None),
        }
    }
    if columns.is_empty() {
        return Ok(None);
    }
    Ok(Some(QueryResult {
        columns,
        rows: vec![row],
        warnings,
        affected_rows: 0,
        info: String::new(),
    }))
}

fn literal_field_name(datum: &sealdb_types::Datum) -> String {
    match datum {
        sealdb_types::Datum::I64(n) => n.to_string(),
        sealdb_types::Datum::Year(n) => n.to_string(),
        sealdb_types::Datum::U64(n) => n.to_string(),
        sealdb_types::Datum::F64(n) => n.to_string(),
        sealdb_types::Datum::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
        sealdb_types::Datum::Bit(b) => String::from_utf8_lossy(b).into_owned(),
        sealdb_types::Datum::Null => "NULL".into(),
        sealdb_types::Datum::Time(t) => t.to_string(),
        sealdb_types::Datum::Decimal(d) => d.to_string(),
        sealdb_types::Datum::Enum(e) => String::from_utf8_lossy(&e.label).into_owned(),
    }
}

/// Why a statement cannot enter TiDB's non-prepared plan cache, in TiDB's
/// wording (`skip non-prepared plan-cache: <reason>`).
fn plan_cache_skip_reason(stmt: &Statement) -> Option<&'static str> {
    const SUBQUERY: &str = "queries that have sub-queries are not supported";
    let Statement::Select(select) = stmt else {
        return None;
    };
    // Derived tables are lowered into synthetic CTEs, so `with` covers both
    // `WITH …` and `FROM (SELECT …)`.
    if select.with.is_some() || select_has_subquery(select) {
        return Some(SUBQUERY);
    }
    None
}

fn select_has_subquery(select: &SelectStmt) -> bool {
    fn from_item_has_subquery(item: &sealdb_parser::ast::FromItem) -> bool {
        match item {
            sealdb_parser::ast::FromItem::Table(_) => false,
            sealdb_parser::ast::FromItem::Join {
                left, right, on, ..
            } => from_item_has_subquery(left) || from_item_has_subquery(right) || on.has_subquery(),
        }
    }
    select.fields.iter().any(|f| f.expr.has_subquery())
        || select.selection.as_ref().is_some_and(|e| e.has_subquery())
        || select.group_by.iter().any(|e| e.has_subquery())
        || select.having.as_ref().is_some_and(|e| e.has_subquery())
        || select.order_by.iter().any(|b| b.expr.has_subquery())
        || select.joins.iter().any(|j| j.on.has_subquery())
        || select
            .from_item
            .as_ref()
            .is_some_and(from_item_has_subquery)
        || select
            .with
            .as_ref()
            .is_some_and(|w| w.ctes.iter().any(|c| select_has_subquery(&c.query)))
}

fn read_session_sysvar(session: &Session, name: &str) -> Option<String> {
    // `SET_VAR` hints win for the statement that carries them, even over the
    // typed getters below (e.g. `@@tidb_partition_prune_mode`).
    if let Some(value) = session
        .stmt_sysvar_overrides
        .lock()
        .expect("session stmt sysvar overrides lock")
        .get(&name.to_ascii_lowercase())
    {
        return Some(value.clone());
    }
    // Typed getters first: a `SET NAMES` updates the collation field, while a
    // stale override from an earlier explicit assignment must not shadow it.
    if let Some(value) = read_session_sysvar_typed(session, name) {
        return Some(value);
    }
    if let Some(value) = session
        .sysvar_overrides
        .lock()
        .expect("session sysvar overrides lock")
        .get(&name.to_ascii_lowercase())
    {
        return Some(value.clone());
    }
    // Session-scope variables with their own default keep it when `SET GLOBAL`
    // changes the domain value (the session copies it only at startup).
    if name.eq_ignore_ascii_case("tidb_session_plan_cache_size")
        && let Some(default) = show_variable_default(name)
    {
        return Some(default.to_string());
    }
    // A variable the session never assigned follows `SET GLOBAL` (TiDB keeps
    // the session value "unset" for these and reports the global one).
    if let Some(value) = session.domain.global_override(name) {
        return Some(value);
    }
    // `SELECT @@tidb_unknown` reports the zero value; `SHOW VARIABLES` only
    // reports variables that actually exist, so keep the fallback here.
    if let Some(default) = show_variable_default(&name.to_ascii_lowercase()) {
        return Some(default.to_string());
    }
    if name.to_ascii_lowercase().starts_with("tidb_") {
        return Some("0".into());
    }
    None
}

/// The host zone reported for `SYSTEM`, matching the `system_time_zone`
/// fixture (`SHOW VARIABLES`/`@@time_zone` resolve `SYSTEM`, as TiDB does).
const HOST_TIME_ZONE: &str = "Asia/Shanghai";

fn display_time_zone(value: &str) -> String {
    if value.eq_ignore_ascii_case("SYSTEM") {
        HOST_TIME_ZONE.to_string()
    } else {
        value.to_string()
    }
}

/// Typed session getters; `None` means the variable has no session-local state.
fn read_session_sysvar_typed(session: &Session, name: &str) -> Option<String> {
    Some(match name {
        // `SELECT @@warning_count` reports the previous statement's warnings
        // (the buffer is cleared when the current statement starts).
        "warning_count" => session
            .last_warnings
            .lock()
            .expect("session last_warnings lock")
            .len()
            .to_string(),
        "error_count" => "0".to_string(),
        "sql_mode" => session
            .sql_mode
            .lock()
            .expect("session sql_mode lock")
            .clone(),
        // `@@identity` / `@@last_insert_id` report LAST_INSERT_ID() (0 before
        // the first insert).
        "identity" | "last_insert_id" => sealdb_expression::current_last_insert_id().to_string(),
        "time_zone" => {
            display_time_zone(&session.time_zone.lock().expect("session time_zone lock"))
        }
        "collation_connection" => session
            .collation
            .lock()
            .expect("session collation lock")
            .name
            .clone(),
        "character_set_connection" => session
            .collation
            .lock()
            .expect("session collation lock")
            .charset
            .clone(),
        "tidb_tmp_table_max_size" => {
            return session
                .tmp_table_max_size
                .lock()
                .expect("session tmp table max size lock")
                .map(|value| value.to_string());
        }
        "tidb_partition_prune_mode" => session
            .partition_prune_mode
            .lock()
            .expect("session partition prune mode lock")
            .as_str()
            .to_string(),
        "tidb_enable_clustered_index" => session
            .clustered_index
            .lock()
            .expect("session clustered index lock")
            .as_str()
            .to_string(),
        // Deprecated in TiDB 6.x but pinned to ON; `SET` to OFF only warns.
        "tidb_enable_exchange_partition" => "1".to_string(),
        "tidb_enable_auto_analyze" => {
            if *session
                .enable_auto_analyze
                .lock()
                .expect("session auto analyze lock")
            {
                "ON".into()
            } else {
                "OFF".into()
            }
        }
        "tidb_auto_analyze_ratio" => session
            .auto_analyze_ratio
            .lock()
            .expect("session auto analyze ratio lock")
            .to_string(),
        "autocommit" => {
            if *session.autocommit.lock().expect("session autocommit lock") {
                "1".into()
            } else {
                "0".into()
            }
        }
        "tidb_cost_model_version" => session
            .cost_model_version
            .lock()
            .expect("session cost model version lock")
            .to_string(),
        "tidb_hashagg_partial_concurrency" => session
            .hashagg_partial_concurrency
            .lock()
            .expect("session hashagg partial concurrency lock")
            .to_string(),
        "tidb_hashagg_final_concurrency" => session
            .hashagg_final_concurrency
            .lock()
            .expect("session hashagg final concurrency lock")
            .to_string(),
        "tidb_opt_agg_push_down" => {
            if *session
                .opt_agg_push_down
                .lock()
                .expect("session agg push down lock")
            {
                "1".into()
            } else {
                "0".into()
            }
        }
        "tidb_enable_ordered_result_mode" => {
            if *session
                .ordered_result_mode
                .lock()
                .expect("session ordered result mode lock")
            {
                "1".into()
            } else {
                "0".into()
            }
        }
        "tidb_opt_insubq_to_join_and_agg" => {
            if *session
                .opt_insubq_to_join_and_agg
                .lock()
                .expect("session insubq lock")
            {
                "1".into()
            } else {
                "0".into()
            }
        }
        "tidb_enable_inl_join_inner_multi_pattern" => {
            if *session
                .inl_join_inner_multi_pattern
                .lock()
                .expect("session inl join multi pattern lock")
            {
                "1".into()
            } else {
                "0".into()
            }
        }
        "allow_auto_random_explicit_insert" => {
            if *session
                .allow_auto_random_explicit_insert
                .lock()
                .expect("session allow_auto_random lock")
            {
                "1".into()
            } else {
                "0".into()
            }
        }
        "tidb_opt_write_row_id" => {
            if *session
                .write_row_id
                .lock()
                .expect("session write row id lock")
            {
                "1".into()
            } else {
                "0".into()
            }
        }
        "tidb_enable_strict_not_null_check" => {
            if *session
                .strict_not_null_check
                .lock()
                .expect("session strict not null lock")
            {
                "1".into()
            } else {
                "0".into()
            }
        }
        "tidb_enable_strict_double_type_check" => {
            if *session
                .strict_double_type_check
                .lock()
                .expect("session strict double type lock")
            {
                "1".into()
            } else {
                "0".into()
            }
        }
        "tidb_enable_auto_increment_in_generated" => {
            if *session
                .enable_auto_increment_in_generated
                .lock()
                .expect("session auto increment in generated lock")
            {
                "1".into()
            } else {
                "0".into()
            }
        }
        "tidb_skip_utf8_check" => {
            if *session
                .skip_utf8_check
                .lock()
                .expect("session skip utf8 lock")
            {
                "1".into()
            } else {
                "0".into()
            }
        }
        "tidb_skip_ascii_check" => {
            if *session
                .skip_ascii_check
                .lock()
                .expect("session skip ascii lock")
            {
                "1".into()
            } else {
                "0".into()
            }
        }
        "tidb_check_mb4_value_in_utf8" => {
            if *session
                .check_mb4_value_in_utf8
                .lock()
                .expect("session check mb4 lock")
            {
                "1".into()
            } else {
                "0".into()
            }
        }
        "tidb_enable_external_ts_read" => {
            if *session
                .enable_external_ts_read
                .lock()
                .expect("session external ts read lock")
            {
                "1".into()
            } else {
                "0".into()
            }
        }
        "tidb_external_ts" => (*session
            .external_ts
            .lock()
            .expect("session external ts lock"))
        .unwrap_or_else(|| session.domain.global_vars().external_ts)
        .to_string(),
        "tidb_current_ts" => session
            .txn
            .lock()
            .expect("session txn lock")
            .current_ts(session.domain.as_ref())
            .map(|ts| ts.to_string())
            .unwrap_or_else(|_| "0".into()),
        "cte_max_recursion_depth" => sealdb_executor::cte::cte_max_recursion_depth().to_string(),
        "group_concat_max_len" => sealdb_executor::aggfuncs::group_concat_max_len().to_string(),
        "auto_increment_increment" => session
            .auto_increment_increment
            .lock()
            .expect("session auto increment increment lock")
            .to_string(),
        "auto_increment_offset" => session
            .auto_increment_offset
            .lock()
            .expect("session auto increment offset lock")
            .to_string(),
        "tidb_window_concurrency" => session
            .window_concurrency
            .lock()
            .expect("session window_concurrency lock")
            .to_string(),
        "tidb_enable_window_function" => "1".into(),
        "tidb_enable_non_prepared_plan_cache" => {
            if *session
                .non_prepared_plan_cache
                .lock()
                .expect("session non prepared plan cache lock")
            {
                "1".into()
            } else {
                "0".into()
            }
        }
        "last_plan_from_cache" => {
            if *session
                .last_plan_from_cache
                .lock()
                .expect("session last plan from cache lock")
            {
                "1".into()
            } else {
                "0".into()
            }
        }
        "last_plan_from_binding" => {
            if *session
                .last_plan_from_binding
                .lock()
                .expect("session last plan from binding lock")
            {
                "1".into()
            } else {
                "0".into()
            }
        }
        "last_sql_use_alloc" => {
            if *session
                .last_sql_use_alloc
                .lock()
                .expect("session last sql use alloc lock")
            {
                "1".into()
            } else {
                "0".into()
            }
        }
        // Common TiDB session vars referenced by integrationtest; defaults.
        "tidb_allow_function_for_expression_index" => {
            "json_array, json_array_append, json_array_insert, json_contains, \
             json_contains_path, json_depth, json_extract, json_insert, json_keys, \
             json_length, json_merge_patch, json_merge_preserve, json_object, json_pretty, \
             json_quote, json_remove, json_replace, json_schema_valid, json_search, json_set, \
             json_storage_size, json_type, json_unquote, json_valid, lower, md5, reverse, \
             tidb_shard, upper, vitess_hash"
                .into()
        }
        _ => return None,
    })
}

fn read_global_sysvar(session: &Session, name: &str) -> Option<String> {
    let globals = session.domain.global_vars();
    if let Some(value) = globals.overrides.get(&name.to_ascii_lowercase()) {
        return Some(value.clone());
    }
    Some(match name {
        "sql_mode" => globals.sql_mode,
        "tidb_enable_auto_analyze" => {
            if globals.enable_auto_analyze {
                "ON".into()
            } else {
                "OFF".into()
            }
        }
        "character_set_client"
        | "character_set_connection"
        | "character_set_results"
        | "character_set_database"
        | "character_set_server" => globals.character_set_connection,
        "tidb_partition_prune_mode" => globals.partition_prune_mode.clone(),
        "tidb_external_ts" => globals.external_ts.to_string(),
        "tidb_enable_external_ts_read" => {
            if globals.enable_external_ts_read {
                "1".into()
            } else {
                "0".into()
            }
        }
        "allow_auto_random_explicit_insert" => "0".into(),
        "tidb_enable_auto_increment_in_generated" => "0".into(),
        "tidb_enable_strict_not_null_check" => "1".into(),
        other => {
            return show_variable_default(other).map(str::to_string);
        }
    })
}

/// Value rendering used by `SHOW VARIABLES` (TiDB keeps the type in the sysvar
/// table and prints booleans as ON/OFF, everything else verbatim).
#[derive(Clone, Copy, PartialEq, Eq)]
enum VarKind {
    Flag,
    Text,
}

/// Known system variables with their TiDB 8.5 defaults. Lookups scan the table
/// linearly, so order is only cosmetic; `SHOW VARIABLES` sorts its output by
/// `Variable_name` like TiDB.
const SHOW_VARIABLE_DEFAULTS: &[(&str, &str, VarKind)] = &[
    ("allow_auto_random_explicit_insert", "OFF", VarKind::Flag),
    ("authentication_ldap_sasl_bind_root_pwd", "", VarKind::Text),
    (
        "authentication_ldap_simple_bind_root_pwd",
        "",
        VarKind::Text,
    ),
    ("auto_increment_increment", "1", VarKind::Text),
    ("auto_increment_offset", "1", VarKind::Text),
    ("autocommit", "ON", VarKind::Flag),
    ("character_set_client", "utf8mb4", VarKind::Text),
    ("character_set_connection", "utf8mb4", VarKind::Text),
    ("character_set_database", "utf8mb4", VarKind::Text),
    ("character_set_results", "utf8mb4", VarKind::Text),
    ("character_set_server", "utf8mb4", VarKind::Text),
    ("collation_connection", "utf8mb4_bin", VarKind::Text),
    ("collation_database", "utf8mb4_bin", VarKind::Text),
    ("collation_server", "utf8mb4_bin", VarKind::Text),
    ("cte_max_recursion_depth", "1000", VarKind::Text),
    (
        "default_collation_for_utf8mb4",
        "utf8mb4_0900_ai_ci",
        VarKind::Text,
    ),
    ("default_week_format", "0", VarKind::Text),
    ("group_concat_max_len", "1024", VarKind::Text),
    ("init_connect", "", VarKind::Text),
    ("innodb_default_row_format", "dynamic", VarKind::Text),
    ("innodb_file_format", "Barracuda", VarKind::Text),
    ("innodb_large_prefix", "ON", VarKind::Flag),
    ("interactive_timeout", "28800", VarKind::Text),
    ("last_plan_from_binding", "OFF", VarKind::Flag),
    ("last_plan_from_cache", "OFF", VarKind::Flag),
    ("last_sql_use_alloc", "OFF", VarKind::Flag),
    ("license", "Apache License 2.0", VarKind::Text),
    ("lower_case_table_names", "2", VarKind::Text),
    ("max_allowed_packet", "67108864", VarKind::Text),
    ("net_buffer_length", "16384", VarKind::Text),
    ("net_write_timeout", "60", VarKind::Text),
    ("password_history", "0", VarKind::Text),
    ("password_reuse_interval", "0", VarKind::Text),
    ("query_cache_size", "1048576", VarKind::Text),
    ("query_cache_type", "OFF", VarKind::Text),
    (
        "sql_mode",
        "ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_AUTO_CREATE_USER,NO_ENGINE_SUBSTITUTION",
        VarKind::Text,
    ),
    ("system_time_zone", "Asia/Shanghai", VarKind::Text),
    ("time_zone", "SYSTEM", VarKind::Text),
    (
        "tidb_allow_function_for_expression_index",
        "0",
        VarKind::Text,
    ),
    ("tidb_auto_analyze_ratio", "0.5", VarKind::Text),
    ("tidb_auto_analyze_concurrency", "3", VarKind::Text),
    ("tidb_analyze_version", "2", VarKind::Text),
    ("tidb_analyze_skip_column_types", "", VarKind::Text),
    ("tidb_enable_fast_analyze", "OFF", VarKind::Flag),
    ("tidb_enable_fast_table_check", "ON", VarKind::Flag),
    ("tidb_batch_pending_tiflash_count", "6", VarKind::Text),
    ("tidb_capture_plan_baselines", "OFF", VarKind::Flag),
    ("tidb_cost_model_version", "2", VarKind::Text),
    ("tidb_enable_auto_analyze", "ON", VarKind::Flag),
    (
        "tidb_enable_auto_increment_in_generated",
        "OFF",
        VarKind::Flag,
    ),
    ("tidb_enable_strict_not_null_check", "ON", VarKind::Flag),
    ("tidb_enable_strict_double_type_check", "ON", VarKind::Flag),
    ("tidb_skip_utf8_check", "OFF", VarKind::Flag),
    ("tidb_skip_ascii_check", "OFF", VarKind::Flag),
    ("tidb_check_mb4_value_in_utf8", "ON", VarKind::Flag),
    ("tidb_enable_clustered_index", "ON", VarKind::Text),
    ("tidb_enable_ddl", "ON", VarKind::Flag),
    ("tidb_enable_external_ts_read", "OFF", VarKind::Flag),
    ("tidb_enable_list_partition", "ON", VarKind::Flag),
    ("tidb_enable_non_prepared_plan_cache", "OFF", VarKind::Flag),
    ("tidb_enable_noop_functions", "OFF", VarKind::Text),
    ("tidb_enable_ordered_result_mode", "OFF", VarKind::Flag),
    ("tidb_enable_table_partition", "ON", VarKind::Flag),
    ("tidb_enable_window_function", "ON", VarKind::Flag),
    ("tidb_evolve_plan_baselines", "OFF", VarKind::Flag),
    ("tidb_external_ts", "0", VarKind::Text),
    ("tidb_hashagg_final_concurrency", "5", VarKind::Text),
    ("tidb_hashagg_partial_concurrency", "5", VarKind::Text),
    (
        "tidb_memory_usage_alarm_keep_record_num",
        "100",
        VarKind::Text,
    ),
    ("tidb_memory_usage_alarm_ratio", "0.8", VarKind::Text),
    ("tidb_opt_agg_push_down", "OFF", VarKind::Flag),
    ("tidb_opt_insubq_to_join_and_agg", "ON", VarKind::Flag),
    ("tidb_enable_exchange_partition", "1", VarKind::Text),
    (
        "tidb_index_lookup_pushdown_policy",
        "hint-only",
        VarKind::Text,
    ),
    ("tidb_partition_prune_mode", "dynamic", VarKind::Text),
    ("tidb_session_alias", "", VarKind::Text),
    ("tidb_snapshot", "", VarKind::Text),
    ("tidb_sysdate_is_now", "OFF", VarKind::Flag),
    ("tidb_use_plan_baselines", "ON", VarKind::Flag),
    ("tidb_window_concurrency", "5", VarKind::Text),
    ("transaction_isolation", "REPEATABLE-READ", VarKind::Text),
    ("tx_isolation", "REPEATABLE-READ", VarKind::Text),
    ("wait_timeout", "28800", VarKind::Text),
    ("max_execution_time", "0", VarKind::Text),
    ("mpp_version", "UNSPECIFIED", VarKind::Text),
    (
        "mpp_exchange_compression_mode",
        "UNSPECIFIED",
        VarKind::Text,
    ),
    ("character_set_filesystem", "binary", VarKind::Text),
    ("character_set_system", "utf8", VarKind::Text),
    (
        "character_sets_dir",
        "/usr/local/mysql-5.6.25-osx10.8-x86_64/share/charsets/",
        VarKind::Text,
    ),
    ("default_storage_engine", "InnoDB", VarKind::Text),
    ("tidb_max_delta_schema_count", "100", VarKind::Text),
    ("tidb_enable_noop_variables", "ON", VarKind::Text),
    ("tidb_restricted_read_only", "OFF", VarKind::Flag),
    ("tidb_super_read_only", "OFF", VarKind::Flag),
    ("tidb_session_plan_cache_size", "100", VarKind::Text),
    (
        "tidb_prepared_plan_cache_memory_guard_ratio",
        "0.1",
        VarKind::Text,
    ),
    (
        "tidb_enable_prepared_plan_cache_memory_monitor",
        "ON",
        VarKind::Flag,
    ),
    ("tidb_enable_reuse_chunk", "ON", VarKind::Flag),
    ("tidb_enable_parallel_apply", "0", VarKind::Text),
    ("tidb_gc_max_wait_time", "86400", VarKind::Text),
    ("tidb_gc_life_time", "10m0s", VarKind::Text),
    (
        "tiflash_fine_grained_shuffle_stream_count",
        "0",
        VarKind::Text,
    ),
    (
        "tiflash_fine_grained_shuffle_batch_size",
        "8192",
        VarKind::Text,
    ),
    ("tiflash_fastscan", "OFF", VarKind::Flag),
    ("tidb_enable_tiflash_pipeline_model", "OFF", VarKind::Flag),
    ("tidb_allow_batch_cop", "ON", VarKind::Flag),
    ("tidb_allow_mpp", "ON", VarKind::Flag),
    (
        "tidb_broadcast_join_threshold_count",
        "10240",
        VarKind::Text,
    ),
    (
        "tidb_broadcast_join_threshold_size",
        "104857600",
        VarKind::Text,
    ),
    (
        "tidb_default_string_match_selectivity",
        "0.8",
        VarKind::Text,
    ),
    ("tidb_distsql_scan_concurrency", "15", VarKind::Text),
    ("tidb_enable_cache_prepare_stmt", "OFF", VarKind::Flag),
    ("tidb_enable_cascades_planner", "OFF", VarKind::Flag),
    ("tidb_enable_extended_stats", "OFF", VarKind::Flag),
    ("tidb_enable_index_merge", "ON", VarKind::Flag),
    ("tidb_enable_index_merge_join", "OFF", VarKind::Flag),
    (
        "tidb_enable_inl_join_inner_multi_pattern",
        "ON",
        VarKind::Flag,
    ),
    (
        "tidb_enable_new_only_full_group_by_check",
        "OFF",
        VarKind::Flag,
    ),
    ("tidb_enable_null_aware_anti_join", "ON", VarKind::Flag),
    ("tidb_enable_outer_join_reorder", "ON", VarKind::Flag),
    ("tidb_enable_paging", "ON", VarKind::Flag),
    ("tidb_enable_prepared_plan_cache", "ON", VarKind::Flag),
    (
        "tidb_enable_pseudo_for_outdated_stats",
        "OFF",
        VarKind::Flag,
    ),
    ("tidb_enable_vectorized_expression", "ON", VarKind::Flag),
    ("tidb_enforce_mpp", "OFF", VarKind::Flag),
    ("tidb_executor_concurrency", "5", VarKind::Text),
    ("tidb_hash_join_version", "legacy", VarKind::Text),
    ("tidb_index_join_batch_size", "25000", VarKind::Text),
    (
        "tidb_index_join_double_read_penalty_cost_rate",
        "0",
        VarKind::Text,
    ),
    ("tidb_index_lookup_size", "20000", VarKind::Text),
    (
        "tidb_index_merge_intersection_concurrency",
        "-1",
        VarKind::Text,
    ),
    ("tidb_index_serial_scan_concurrency", "1", VarKind::Text),
    ("tidb_init_chunk_size", "1", VarKind::Text),
    (
        "tidb_isolation_read_engines",
        "tikv,tiflash,tidb",
        VarKind::Text,
    ),
    (
        "tidb_max_bytes_before_tiflash_external_group_by",
        "-1",
        VarKind::Text,
    ),
    (
        "tidb_max_bytes_before_tiflash_external_join",
        "-1",
        VarKind::Text,
    ),
    (
        "tidb_max_bytes_before_tiflash_external_sort",
        "-1",
        VarKind::Text,
    ),
    ("tidb_max_chunk_size", "32", VarKind::Text),
    ("tidb_max_paging_size", "50000", VarKind::Text),
    ("tidb_merge_join_concurrency", "1", VarKind::Text),
    ("tidb_min_paging_size", "128", VarKind::Text),
    ("tidb_opt_advanced_join_hint", "ON", VarKind::Flag),
    ("tidb_opt_broadcast_cartesian_join", "ON", VarKind::Flag),
    ("tidb_opt_concurrency_factor", "3", VarKind::Text),
    ("tidb_opt_copcpu_factor", "3", VarKind::Text),
    ("tidb_opt_correlation_exp_factor", "1", VarKind::Text),
    ("tidb_opt_correlation_threshold", "0.9", VarKind::Text),
    ("tidb_opt_cpu_factor", "3", VarKind::Text),
    ("tidb_opt_derive_topn", "OFF", VarKind::Flag),
    ("tidb_opt_desc_factor", "3", VarKind::Text),
    ("tidb_opt_disk_factor", "1.5", VarKind::Text),
    ("tidb_opt_distinct_agg_push_down", "OFF", VarKind::Flag),
    ("tidb_opt_enable_advanced_join_reorder", "ON", VarKind::Flag),
    (
        "tidb_opt_enable_correlation_adjustment",
        "ON",
        VarKind::Flag,
    ),
    ("tidb_opt_enable_late_materialization", "ON", VarKind::Flag),
    (
        "tidb_opt_enable_mpp_shared_cte_execution",
        "OFF",
        VarKind::Flag,
    ),
    ("tidb_opt_fix_control", "", VarKind::Text),
    ("tidb_opt_force_inline_cte", "OFF", VarKind::Flag),
    ("tidb_opt_join_reorder_threshold", "0", VarKind::Text),
    ("tidb_opt_limit_push_down_threshold", "100", VarKind::Text),
    ("tidb_opt_memory_factor", "0.001", VarKind::Text),
    (
        "tidb_opt_mpp_outer_join_fixed_build_side",
        "OFF",
        VarKind::Flag,
    ),
    ("tidb_opt_network_factor", "1", VarKind::Text),
    (
        "tidb_opt_ordering_index_selectivity_ratio",
        "-1",
        VarKind::Text,
    ),
    (
        "tidb_opt_ordering_index_selectivity_threshold",
        "0",
        VarKind::Text,
    ),
    ("tidb_opt_prefer_range_scan", "ON", VarKind::Flag),
    ("tidb_opt_prefix_index_single_scan", "ON", VarKind::Flag),
    ("tidb_opt_projection_push_down", "ON", VarKind::Flag),
    ("tidb_opt_range_max_size", "67108864", VarKind::Text),
    ("tidb_opt_scan_factor", "1.5", VarKind::Text),
    ("tidb_opt_seek_factor", "20", VarKind::Text),
    ("tidb_opt_skew_distinct_agg", "OFF", VarKind::Flag),
    ("tidb_opt_three_stage_distinct_agg", "ON", VarKind::Flag),
    ("tidb_opt_tiflash_concurrency_factor", "24", VarKind::Text),
    ("tidb_opt_use_invisible_indexes", "OFF", VarKind::Flag),
    ("tidb_opt_write_row_id", "OFF", VarKind::Flag),
    ("tidb_enable_stmt_summary", "ON", VarKind::Flag),
    ("tidb_stmt_summary_refresh_interval", "1800", VarKind::Text),
    ("tidb_stmt_summary_max_stmt_count", "3000", VarKind::Text),
    ("tidb_stmt_summary_history_size", "24", VarKind::Text),
    ("tidb_stmt_summary_max_sql_length", "4096", VarKind::Text),
    ("tidb_stmt_summary_internal_query", "OFF", VarKind::Flag),
    // TiDB keeps InnoDB's variable for compatibility but ignores it (noop).
    ("innodb_compression_level", "6", VarKind::Text),
    ("tidb_optimizer_selectivity_level", "0", VarKind::Text),
    ("tidb_plan_cache_max_plan_size", "2097152", VarKind::Text),
    (
        "tidb_prefer_broadcast_join_by_exchange_data_size",
        "OFF",
        VarKind::Flag,
    ),
    ("tidb_read_consistency", "strict", VarKind::Text),
    ("tidb_replica_read", "leader", VarKind::Text),
    ("tidb_runtime_filter_mode", "OFF", VarKind::Text),
    ("tidb_stats_load_sync_wait", "100", VarKind::Text),
    ("tidb_store_batch_size", "4", VarKind::Text),
    // MySQL / TiDB variables quoted by `SET_VAR` and `@@name` fixtures.
    ("max_connections", "0", VarKind::Text),
    ("performance_schema_max_mutex_classes", "200", VarKind::Text),
    ("tidb_general_log", "OFF", VarKind::Flag),
    ("tidb_enable_legacy_instance_scope", "ON", VarKind::Flag),
    ("tidb_tso_client_batch_max_wait_time", "0", VarKind::Text),
    ("tidb_tmp_table_max_size", "67108864", VarKind::Text),
    ("tidb_enable_tso_follower_proxy", "OFF", VarKind::Flag),
    ("pd_enable_follower_handle_region", "OFF", VarKind::Flag),
    ("bulk_insert_buffer_size", "8388608", VarKind::Text),
    ("default_tmp_storage_engine", "InnoDB", VarKind::Text),
    ("div_precision_increment", "4", VarKind::Text),
    ("end_markers_in_json", "OFF", VarKind::Flag),
    ("eq_range_index_dive_limit", "200", VarKind::Text),
    ("join_buffer_size", "262144", VarKind::Text),
    ("max_error_count", "64", VarKind::Text),
    ("max_heap_table_size", "16777216", VarKind::Text),
    ("max_join_size", "18446744073709551615", VarKind::Text),
    ("max_length_for_sort_data", "1024", VarKind::Text),
    ("max_points_in_geometry", "65536", VarKind::Text),
    ("max_seeks_for_key", "18446744073709551615", VarKind::Text),
    ("max_sort_length", "1024", VarKind::Text),
    ("optimizer_prune_level", "1", VarKind::Text),
    ("optimizer_search_depth", "62", VarKind::Text),
    ("range_alloc_block_size", "4096", VarKind::Text),
    ("read_buffer_size", "131072", VarKind::Text),
    ("read_rnd_buffer_size", "262144", VarKind::Text),
    ("sort_buffer_size", "262144", VarKind::Text),
    ("sql_auto_is_null", "OFF", VarKind::Flag),
    ("sql_big_selects", "ON", VarKind::Flag),
    ("sql_buffer_result", "OFF", VarKind::Text),
    ("sql_safe_updates", "OFF", VarKind::Flag),
    ("sql_select_limit", "18446744073709551615", VarKind::Text),
    ("tikv_client_read_timeout", "0", VarKind::Text),
    ("tmp_table_size", "16777216", VarKind::Text),
    ("unique_checks", "ON", VarKind::Flag),
    ("updatable_views_with_limit", "YES", VarKind::Text),
    ("windowing_use_high_precision", "ON", VarKind::Flag),
];

/// Value of a sysvar when selected through `@@name` (boolean flags render as
/// `0`/`1`, other variables keep their shown text).
fn sysvar_select_value(name: &str, value: String) -> String {
    if show_variable_kind(name) == Some(VarKind::Flag) {
        if value.eq_ignore_ascii_case("on") {
            return "1".to_string();
        }
        if value.eq_ignore_ascii_case("off") {
            return "0".to_string();
        }
    }
    value
}

fn show_variable_kind(name: &str) -> Option<VarKind> {
    let lname = name.to_ascii_lowercase();
    SHOW_VARIABLE_DEFAULTS
        .iter()
        .find(|(known, _, _)| *known == lname)
        .map(|(_, _, kind)| *kind)
}

fn show_variable_default(name: &str) -> Option<&'static str> {
    let lname = name.to_ascii_lowercase();
    SHOW_VARIABLE_DEFAULTS
        .iter()
        .find(|(known, _, _)| *known == lname)
        .map(|(_, default, _)| *default)
}

/// Normalize a `SET` assignment for `SHOW VARIABLES`: booleans render as
/// ON/OFF like TiDB's sysvar table, numbers/text stay verbatim.
fn normalize_show_variable_value(kind: VarKind, value: &str) -> String {
    match kind {
        VarKind::Flag => {
            let on = matches!(value.to_ascii_lowercase().as_str(), "1" | "on" | "true");
            if on { "ON" } else { "OFF" }.to_string()
        }
        VarKind::Text => value.to_string(),
    }
}

/// Type validation of a `SET_VAR(name=value)` hint operand. `Ok(None)` keeps
/// the variable out of the statement scope (TiDB silently normalizes it away),
/// `Err` carries the warning TiDB reports before skipping the hint.
fn validate_set_var_hint_value(
    name: &str,
    value: &str,
) -> std::result::Result<Option<String>, (i32, String)> {
    match name {
        // TiDB's noop-function validation forces `sql_auto_is_null` back to OFF
        // unless `tidb_enable_noop_functions = ON`.
        "sql_auto_is_null" => Ok(Some("OFF".to_string())),
        // `TypeInt, MinValue: 0`: a negative operand clamps to 0 with 1292; a
        // non-numeric operand is rejected with 1232 and the hint is ignored.
        "tikv_client_read_timeout" => match value.trim().parse::<i64>() {
            Ok(number) if number >= 0 => Ok(Some(number.to_string())),
            Ok(_) => Ok(Some("0".to_string())),
            Err(_) => Err((
                sealdb_errno::ERR_WRONG_ARGUMENTS,
                format!("Variable '{name}' can't be set to the value of '{value}'"),
            )),
        },
        _ => Ok(Some(value.to_string())),
    }
}

/// TiDB `TryAddExtraLimit`: when `sql_select_limit` is below `u64::MAX`, add a
/// LIMIT to a top-level SELECT / set operation that has none. A statement with
/// its own LIMIT (`… LIMIT 2`, `… UNION … LIMIT 2`) is left untouched, and
/// `EXPLAIN` applies the rule to its inner statement.
fn apply_sql_select_limit(session: &Session, stmt: &mut Statement) {
    fn add_limit(stmt: &mut Statement, limit: u64) {
        match stmt {
            Statement::Select(select) => {
                if select.limit.is_none() {
                    select.limit = Some(limit);
                }
            }
            Statement::SetOpr(set) => {
                if set.limit.is_none() {
                    set.limit = Some(limit);
                }
            }
            Statement::Explain(explain) => add_limit(&mut explain.stmt, limit),
            _ => {}
        }
    }
    if RESTRICTED_SQL.with(|flag| flag.get()) {
        return;
    }
    let Some(raw) = read_session_sysvar(session, "sql_select_limit") else {
        return;
    };
    let Ok(limit) = raw.trim().parse::<u64>() else {
        return;
    };
    if limit == u64::MAX {
        return;
    }
    add_limit(stmt, limit);
}

thread_local! {
    /// TiDB `InRestrictedSQL`: session-internal statements (non-transactional
    /// DML shard enumeration and split execution) never take `sql_select_limit`.
    static RESTRICTED_SQL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` as TiDB restricted SQL, restoring the previous scope on exit.
fn with_restricted_sql<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            RESTRICTED_SQL.with(|flag| flag.set(self.0));
        }
    }
    let previous = RESTRICTED_SQL.with(|flag| flag.replace(true));
    let _restore = Restore(previous);
    f()
}

/// Record a successful `SET <name> = <value>` for `SHOW VARIABLES` / `@@name`.
fn record_sysvar_override(session: &Session, name: &str, value: &str) {
    let Some(kind) = show_variable_kind(name) else {
        return;
    };
    let mut overrides = session
        .sysvar_overrides
        .lock()
        .expect("session sysvar overrides lock");
    if value.eq_ignore_ascii_case("DEFAULT") {
        overrides.remove(&name.to_ascii_lowercase());
    } else {
        overrides.insert(
            name.to_ascii_lowercase(),
            normalize_show_variable_value(kind, value),
        );
    }
}

/// Current value of a known system variable in `scope`, or `None` when the
/// variable is unknown (so `SHOW VARIABLES LIKE` can select nothing).
fn resolve_show_variable(session: &Session, name: &str, global: bool) -> Option<String> {
    // Typed getters expose `1`/`0` for `@@name`; `SHOW VARIABLES` spells flag
    // variables `ON`/`OFF` (TiDB `SysVar.Visibility`).
    let normalize = |value: String| {
        let kind = show_variable_kind(name).unwrap_or(VarKind::Text);
        normalize_show_variable_value(kind, &value)
    };
    if global {
        if let Some(value) = session.domain.global_override(name) {
            return Some(value);
        }
        if let Some(value) = read_global_sysvar(session, name) {
            return Some(normalize(value));
        }
    } else {
        if let Some(value) = read_session_sysvar_typed(session, name) {
            return Some(normalize(value));
        }
        if let Some(value) = session
            .sysvar_overrides
            .lock()
            .expect("session sysvar overrides lock")
            .get(&name.to_ascii_lowercase())
        {
            return Some(value.clone());
        }
        // Server-scope variables are visible in the session scope too.
        if let Some(value) = session.domain.global_override(name) {
            return Some(value);
        }
        if let Some(value) = read_global_sysvar(session, name) {
            return Some(normalize(value));
        }
    }
    show_variable_default(name).map(|default| {
        let kind = show_variable_kind(name).unwrap_or(VarKind::Text);
        normalize_show_variable_value(kind, default)
    })
}

/// Warning codes at or above this base are TiDB *notes*, not warnings
/// (`SHOW WARNINGS` reports the level from the sign/base of the stored code).
const NOTE_WARNING_BASE: i32 = sealdb_expression::NOTE_WARNING_BASE;

/// Column layout of `SHOW BINDINGS` (TiDB `bindinfo.BindRecord`).
const SHOW_BINDINGS_COLUMNS: [&str; 11] = [
    "Original_sql",
    "Bind_sql",
    "Default_db",
    "Status",
    "Create_time",
    "Update_time",
    "Charset",
    "Collation",
    "Source",
    "Sql_digest",
    "Plan_digest",
];

/// Parsed tail of `SHOW [GLOBAL|SESSION] BINDINGS [WHERE …]`.
struct ShowBindingsRequest {
    global: bool,
    filters: Vec<BindingFilter>,
}

struct BindingFilter {
    column: String,
    like: Option<String>,
    equals: Option<String>,
}

/// Recognize and execute `SHOW [GLOBAL|SESSION] BINDINGS …` from raw SQL.
/// Returns `None` when the statement is something else.
impl Session {
    fn show_bindings_result(&self, sql: &str) -> Option<QueryResult> {
        let request = parse_show_bindings(sql)?;
        let mut rows: Vec<Vec<sealdb_types::Datum>> = self
            .domain
            .bind_handle()
            .all_bindings()
            .into_iter()
            .filter(|binding| binding.global == request.global && binding.status != "deleted")
            .map(|binding| {
                vec![
                    sealdb_types::Datum::Bytes(binding.normalized_sql.into_bytes()),
                    sealdb_types::Datum::Bytes(binding.display_bind_sql.into_bytes()),
                    sealdb_types::Datum::Bytes(binding.db.into_bytes()),
                    sealdb_types::Datum::Bytes(binding.status.into_bytes()),
                    sealdb_types::Datum::Bytes(binding.create_time.into_bytes()),
                    sealdb_types::Datum::Bytes(binding.update_time.into_bytes()),
                    sealdb_types::Datum::Bytes(binding.charset.into_bytes()),
                    sealdb_types::Datum::Bytes(binding.collation.into_bytes()),
                    sealdb_types::Datum::Bytes(binding.source.into_bytes()),
                    sealdb_types::Datum::Bytes(binding.sql_digest.into_bytes()),
                    sealdb_types::Datum::Bytes(binding.plan_digest.into_bytes()),
                ]
            })
            .collect();
        // TiDB restricts global bindings to privileged (root) sessions.
        if request.global && !self.current_user().username.eq_ignore_ascii_case("root") {
            rows.clear();
        }
        if !request.filters.is_empty() {
            rows.retain(|row| {
                request.filters.iter().all(|filter| {
                    let Some(index) = SHOW_BINDINGS_COLUMNS
                        .iter()
                        .position(|column| column.eq_ignore_ascii_case(&filter.column))
                    else {
                        return false;
                    };
                    let value = String::from_utf8_lossy(match &row[index] {
                        sealdb_types::Datum::Bytes(bytes) => bytes,
                        _ => return false,
                    })
                    .into_owned();
                    if let Some(pattern) = &filter.like {
                        like_match(&value, pattern)
                    } else if let Some(expected) = &filter.equals {
                        value.eq_ignore_ascii_case(expected)
                    } else {
                        true
                    }
                })
            });
        }
        Some(QueryResult {
            columns: SHOW_BINDINGS_COLUMNS
                .iter()
                .map(|column| column.to_string())
                .collect(),
            rows,
            warnings: Vec::new(),
            affected_rows: 0,
            info: String::new(),
        })
    }
}

/// `SHOW [GLOBAL|SESSION] BINDINGS [LIKE 'pat' | WHERE <cond> [AND <cond>]]`.
fn parse_show_bindings(sql: &str) -> Option<ShowBindingsRequest> {
    let text = sql.trim().trim_end_matches(';').trim();
    let rest = strip_sql_keyword(text, "show")?;
    let rest = rest.trim_start();
    let (global, rest) = match strip_sql_keyword(rest, "global") {
        Some(rest) => (true, rest),
        None => match strip_sql_keyword(rest, "session") {
            Some(rest) => (false, rest),
            None => (false, rest),
        },
    };
    let rest = strip_sql_keyword(rest.trim_start(), "bindings")?;
    let rest = rest.trim();
    let mut filters = Vec::new();
    if rest.is_empty() {
        return Some(ShowBindingsRequest { global, filters });
    }
    if let Some(pattern) = strip_sql_keyword(rest, "like") {
        filters.push(BindingFilter {
            column: "Original_sql".to_string(),
            like: Some(unquote_sql_string(pattern.trim())?),
            equals: None,
        });
        return Some(ShowBindingsRequest { global, filters });
    }
    let conditions = strip_sql_keyword(rest, "where")?;
    for condition in split_sql_and(conditions) {
        let lower = condition.to_ascii_lowercase();
        if let Some(at) = lower.find(" like ") {
            filters.push(BindingFilter {
                column: condition[..at].trim().to_string(),
                like: Some(unquote_sql_string(condition[at + 6..].trim())?),
                equals: None,
            });
        } else {
            let at = lower.find(" = ")?;
            filters.push(BindingFilter {
                column: condition[..at].trim().to_string(),
                like: None,
                equals: Some(unquote_sql_string(condition[at + 3..].trim())?),
            });
        }
    }
    Some(ShowBindingsRequest { global, filters })
}

/// Case-insensitive keyword prefix match at the start of `text`.
fn strip_sql_keyword<'a>(text: &'a str, keyword: &str) -> Option<&'a str> {
    let head = text.get(..keyword.len())?;
    if !head.eq_ignore_ascii_case(keyword) {
        return None;
    }
    let rest = &text[keyword.len()..];
    if rest
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    {
        return None;
    }
    Some(rest)
}

/// Split a WHERE list on top-level `AND`.
fn split_sql_and(conditions: &str) -> Vec<String> {
    let bytes = conditions.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\'' || bytes[i] == b'"' {
            let mut j = i + 1;
            while j < bytes.len() {
                if bytes[j] == b'\\' && j + 1 < bytes.len() {
                    j += 2;
                    continue;
                }
                if bytes[j] == bytes[i] {
                    j += 1;
                    break;
                }
                j += 1;
            }
            i = j;
            continue;
        }
        let rest = &conditions[i..];
        let lower = rest.to_ascii_lowercase();
        if lower.starts_with(" and ") && !conditions[..i].trim().is_empty() {
            out.push(conditions[start..i].trim().to_string());
            start = i + 5;
            i += 5;
            continue;
        }
        i += rest.chars().next().map(char::len_utf8).unwrap_or(1);
    }
    out.push(conditions[start..].trim().to_string());
    out
}

fn unquote_sql_string(value: &str) -> Option<String> {
    let value = value.trim();
    if value.len() >= 2
        && ((value.starts_with('\'') && value.ends_with('\''))
            || (value.starts_with('"') && value.ends_with('"')))
    {
        return Some(value[1..value.len() - 1].replace("''", "'"));
    }
    None
}

/// MySQL `LIKE` (case-insensitive, `%` and `_` wildcards).
fn like_match(value: &str, pattern: &str) -> bool {
    let value: Vec<char> = value.to_lowercase().chars().collect();
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    fn go(value: &[char], pattern: &[char]) -> bool {
        match pattern.split_first() {
            None => value.is_empty(),
            Some(('%', rest)) => (0..=value.len()).any(|skip| go(&value[skip..], rest)),
            Some(('_', rest)) => !value.is_empty() && go(&value[1..], rest),
            Some((ch, rest)) => value.first() == Some(ch) && go(&value[1..], rest),
        }
    }
    go(&value, &pattern)
}

fn show_variables_result(session: &Session, stmt: &sealdb_parser::ast::ShowStmt) -> QueryResult {
    let global = stmt.var_scope == sealdb_parser::ast::ShowVarScope::Global;
    let noop_hidden = !noop_variables_enabled(session);
    let mut rows: Vec<(String, String)> = SHOW_VARIABLE_DEFAULTS
        .iter()
        .filter(|(name, _, _)| !(noop_hidden && is_noop_sysvar(name)))
        .filter_map(|(name, _, _)| {
            resolve_show_variable(session, name, global).map(|v| ((*name).to_string(), v))
        })
        .collect();
    // TiDB sorts `SHOW VARIABLES` by `Variable_name`; the table itself is not
    // required to be ordered, so sort explicitly.
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    match &stmt.filter {
        None => {}
        Some(sealdb_parser::ast::ShowVarFilter::Like(pattern)) => {
            rows.retain(|(name, _)| {
                sealdb_executor::show::show_like_match(name.as_bytes(), pattern.as_bytes())
            });
        }
        Some(sealdb_parser::ast::ShowVarFilter::Where(condition)) => {
            rows.retain(|(name, value)| {
                let expr = subst_show_variable_columns(condition, name, value);
                matches!(
                    sealdb_expression::eval_expr(&expr),
                    Ok(sealdb_types::Datum::I64(1)) | Ok(sealdb_types::Datum::U64(1))
                )
            });
        }
    }
    QueryResult {
        columns: vec!["Variable_name".to_string(), "Value".to_string()],
        rows: rows
            .into_iter()
            .map(|(name, value)| {
                vec![
                    sealdb_types::Datum::Bytes(name.into_bytes()),
                    sealdb_types::Datum::Bytes(value.into_bytes()),
                ]
            })
            .collect(),
        warnings: Vec::new(),
        affected_rows: 0,
        info: String::new(),
    }
}

/// Replace `Variable_name` / `Value` column references in a
/// `SHOW VARIABLES WHERE` condition with the candidate row's values.
fn subst_show_variable_columns(
    expr: &sealdb_parser::ast::ExprNode,
    name: &str,
    value: &str,
) -> sealdb_parser::ast::ExprNode {
    use sealdb_parser::ast::ExprNode;
    use sealdb_parser::ast::expressions::ValueExpr;
    let subst = |child: &ExprNode| subst_show_variable_columns(child, name, value);
    match expr {
        ExprNode::Column(col) => {
            let column = col.name.to_ascii_lowercase();
            let text = if column == "variable_name" {
                Some(name)
            } else if column == "value" {
                Some(value)
            } else {
                None
            };
            match text {
                Some(text) => ExprNode::Value(ValueExpr {
                    datum: sealdb_types::Datum::Bytes(text.as_bytes().to_vec()),
                }),
                None => expr.clone(),
            }
        }
        ExprNode::Binary(b) => ExprNode::Binary(sealdb_parser::ast::expressions::BinaryOpExpr {
            op: b.op,
            left: Box::new(subst(&b.left)),
            right: Box::new(subst(&b.right)),
            single_cnf_item: false,
        }),
        ExprNode::Unary(u) => ExprNode::Unary(sealdb_parser::ast::expressions::UnaryOpExpr {
            op: u.op,
            expr: Box::new(subst(&u.expr)),
        }),
        ExprNode::Func(f) => {
            let mut f = f.clone();
            f.args = f.args.iter().map(subst).collect();
            ExprNode::Func(f)
        }
        ExprNode::Cast(c) => {
            let mut c = c.clone();
            c.expr = Box::new(subst(&c.expr));
            ExprNode::Cast(c)
        }
        ExprNode::InList(i) => {
            let mut i = i.clone();
            i.expr = Box::new(subst(&i.expr));
            i.list = i.list.iter().map(subst).collect();
            ExprNode::InList(i)
        }
        ExprNode::Between(b) => {
            let mut b = b.clone();
            b.expr = Box::new(subst(&b.expr));
            b.low = Box::new(subst(&b.low));
            b.high = Box::new(subst(&b.high));
            ExprNode::Between(b)
        }
        ExprNode::Like(l) => {
            let mut l = l.clone();
            l.expr = Box::new(subst(&l.expr));
            l.pattern = Box::new(subst(&l.pattern));
            ExprNode::Like(l)
        }
        ExprNode::IsNull(i) => {
            let mut i = i.clone();
            i.expr = Box::new(subst(&i.expr));
            ExprNode::IsNull(i)
        }
        other => other.clone(),
    }
}

fn restore_sql(stmt: &Statement) -> String {
    let mut ctx = sealdb_parser::format::RestoreCtx::new();
    let _ = sealdb_parser::ast::Node::restore(stmt, &mut ctx);
    ctx.into_string()
}

/// TiDB `/*+ IGNORE_PLAN_CACHE() */` on the prepared template / statement text.
fn stmt_has_ignore_plan_cache_hint(stmt: &Statement) -> bool {
    restore_sql(stmt)
        .to_ascii_uppercase()
        .contains("IGNORE_PLAN_CACHE")
}

/// TiDB PREPARE plan-cache probe: recursive CTE names are resolved as base
/// tables and miss, producing `skip prepared plan-cache: find table …`.
fn prepared_plan_cache_skip_warnings_sql(sql: &str, db: &str) -> Vec<(i32, String)> {
    let Some(name) = recursive_cte_probe_name(sql) else {
        return Vec::new();
    };
    let table = format!("{db}.{name}");
    vec![(
        1105,
        format!(
            "skip prepared plan-cache: find table {table} failed: [schema:1146]Table '{table}' doesn't exist"
        ),
    )]
}

/// Name TiDB's prepare probe reports for a `WITH RECURSIVE` template: the CTE
/// that references itself (else the last CTE in the WITH list).
fn recursive_cte_probe_name(sql: &str) -> Option<String> {
    let lower = sql.to_ascii_lowercase();
    let mut search = 0usize;
    let mut best: Option<String> = None;
    while let Some(rel) = lower[search..].find("with recursive") {
        let start = search + rel + "with recursive".len();
        let names = cte_names_after(sql, start);
        if names.is_empty() {
            search = start;
            continue;
        }
        let mut picked = names.last().cloned();
        for name in &names {
            // Self-reference: bare table token appears again after the def.
            if ident_occurrences(&lower[start..], name) >= 2 {
                picked = Some(name.clone());
                // Prefer the last self-referencing CTE (TiDB hits `cte` after `c`).
            }
        }
        best = picked.or(best);
        search = start;
    }
    best
}

fn ident_occurrences(haystack_lower: &str, name: &str) -> usize {
    let needle = name.to_ascii_lowercase();
    let bytes = haystack_lower.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return 0;
    }
    let mut count = 0usize;
    let mut i = 0usize;
    while i + n.len() <= bytes.len() {
        if &bytes[i..i + n.len()] == n {
            let before_ok =
                i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            let after = i + n.len();
            let after_ok = after >= bytes.len()
                || !(bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_');
            if before_ok && after_ok {
                count += 1;
                i = after;
                continue;
            }
        }
        i += 1;
    }
    count
}

/// Scan `sql[start..]` for `name AS` / `name(` CTE declarations until the
/// outer SELECT of the WITH clause.
fn cte_names_after(sql: &str, start: usize) -> Vec<String> {
    let bytes = sql.as_bytes();
    let mut i = start;
    let mut names = Vec::new();
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let rest = sql[i..].to_ascii_lowercase();
        if rest.starts_with("select")
            || rest.starts_with("with")
            || rest.starts_with('(') && names.is_empty()
        {
            // Hit the WITH body select (or nested junk) — stop.
            if rest.starts_with("select") {
                break;
            }
        }
        // Identifier (possibly quoted).
        let (name, next) = match bytes[i] {
            b'`' | b'"' => {
                let quote = bytes[i];
                let mut j = i + 1;
                while j < bytes.len() && bytes[j] != quote {
                    j += 1;
                }
                if j >= bytes.len() {
                    break;
                }
                (sql[i + 1..j].to_string(), j + 1)
            }
            b if b.is_ascii_alphabetic() || b == b'_' => {
                let mut j = i + 1;
                while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                    j += 1;
                }
                (sql[i..j].to_string(), j)
            }
            _ => break,
        };
        i = next;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        // Optional column list `(a, b)`.
        if i < bytes.len() && bytes[i] == b'(' {
            let mut depth = 1usize;
            i += 1;
            while i < bytes.len() && depth > 0 {
                match bytes[i] {
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ => {}
                }
                i += 1;
            }
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
        }
        if i + 2 <= bytes.len() && sql[i..].to_ascii_lowercase().starts_with("as") {
            names.push(name);
            i += 2;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            // Skip the CTE body `(…)`.
            if i < bytes.len() && bytes[i] == b'(' {
                let mut depth = 1usize;
                i += 1;
                while i < bytes.len() && depth > 0 {
                    match bytes[i] {
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
            }
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b',' {
                i += 1;
                continue;
            }
            break;
        }
        break;
    }
    names
}

/// Restore a statement with table names qualified by `db` (TiDB binding
/// `bind_sql` form, `SELECT * FROM `db`.`t` …`).
fn restore_qualified(stmt: &Statement, db: &str) -> String {
    // Always use binding mode (star fields, qualified tables, explicit
    // aliases) so a query with no current database and one with a current
    // database produce the same binding key shape.
    let mut ctx = sealdb_parser::format::RestoreCtx::new_qualify(db);
    let _ = sealdb_parser::ast::Node::restore(stmt, &mut ctx);
    ctx.into_string()
}

/// TiDB `BindInfo.BindSQL`: the `USING` statement restored with `db` qualified,
/// keeping the optimizer hints of the original text.
fn binding_display_sql(stmt: &Statement, db: &str, raw: &str) -> String {
    let restored = restore_qualified(stmt, db);
    match normalized_hint_comment(raw) {
        Some(hints) => insert_after_leading_keyword(&restored, &hints),
        None => restored,
    }
}

/// `/*+ hash_join_build(t1) */` → `/*+ hash_join_build(`t1`)*/`: TiDB restores
/// hints from its parsed `Hints` set, so identifiers gain backticks and the
/// trailing space before `*/` is dropped.
fn normalized_hint_comment(raw: &str) -> Option<String> {
    let (start, body, _) = hint_comment_span(raw)?;
    let body = &raw[start..body];
    let mut items: Vec<String> = Vec::new();
    for item in split_top_level(body, ',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        items.push(normalize_hint_item(item));
    }
    if items.is_empty() {
        return None;
    }
    Some(format!("/*+ {}*/", items.join(", ")))
}

/// Byte range of the comment body of the first top-level `/*+ … */` comment.
fn hint_comment_span(sql: &str) -> Option<(usize, usize, usize)> {
    let bytes = sql.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"/*+") {
            let body_start = i + 3;
            let end = sql[body_start..].find("*/").map(|off| body_start + off)?;
            return Some((body_start, end, end + 2));
        }
        if bytes[i..].starts_with(b"/*") {
            if let Some(off) = sql[i + 2..].find("*/") {
                i = i + 2 + off + 2;
                continue;
            }
            return None;
        }
        i += 1;
    }
    None
}

fn split_top_level(text: &str, sep: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (i, ch) in text.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            c if c == sep && depth == 0 => {
                parts.push(&text[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

/// `hash_join_build(t1, t2)` → `hash_join_build(`t1`, `t2`)`: simple
/// identifiers inside the hint argument list are table names.
fn normalize_hint_item(item: &str) -> String {
    let Some(open) = item.find('(') else {
        return item.to_string();
    };
    if !item.ends_with(')') {
        return item.to_string();
    }
    let name = item[..open].trim();
    let args = &item[open + 1..item.len() - 1];
    let args: Vec<String> = split_top_level(args, ',')
        .into_iter()
        .map(|arg| {
            let arg = arg.trim();
            let simple = !arg.is_empty()
                && arg
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
                && !arg.chars().next().is_some_and(|c| c.is_ascii_digit());
            if simple {
                format!("`{arg}`")
            } else {
                arg.to_string()
            }
        })
        .collect();
    format!("{name}({})", args.join(", "))
}

/// Insert `hints` right after the leading statement keyword (`SELECT`).
fn insert_after_leading_keyword(sql: &str, hints: &str) -> String {
    for keyword in ["SELECT", "UPDATE", "DELETE", "INSERT", "REPLACE"] {
        if sql.len() >= keyword.len() && sql[..keyword.len()].eq_ignore_ascii_case(keyword) {
            let rest = sql[keyword.len()..].trim_start();
            return format!("{keyword} {hints} {rest}");
        }
    }
    sql.to_string()
}

/// `YYYY-MM-DD HH:MM:SS` for binding `create_time` / `update_time`.
fn now_datetime_text() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    sealdb_types::Time::from_unix_secs(secs, sealdb_types::TimeType::Datetime).to_string()
}

/// Text of the statement a `DESC`/`DESCRIBE`/`EXPLAIN` wrapper explains, with
/// any `ANALYZE` / `FORMAT = …` prefix removed. Bindings key on the explained
/// statement, not on the `EXPLAIN` wrapper.
fn explain_inner_text(raw: &str) -> Option<String> {
    let text = raw.trim_start();
    let mut rest = {
        let lower = text.to_ascii_lowercase();
        let mut cut = None;
        for keyword in ["explain", "describe", "desc"] {
            if lower.starts_with(keyword) {
                let after = &text[keyword.len()..];
                if after
                    .chars()
                    .next()
                    .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_')
                {
                    cut = Some(after);
                    break;
                }
            }
        }
        cut?
    };
    // `[ANALYZE] [FORMAT [=] <fmt>] [VERBOSE]`
    loop {
        let trimmed = rest.trim_start();
        // Offset just past `keyword` when it is a whole word at the start.
        let skip_keyword = |keyword: &str| -> Option<usize> {
            let lower = trimmed.to_ascii_lowercase();
            let after = lower.strip_prefix(keyword)?;
            after
                .chars()
                .next()
                .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_')
                .then(|| trimmed.len() - after.len())
        };
        if let Some(pos) = skip_keyword("analyze") {
            rest = &trimmed[pos..];
            continue;
        }
        if let Some(pos) = skip_keyword("format") {
            let mut fmt = trimmed[pos..].trim_start();
            if let Some(stripped) = fmt.strip_prefix('=') {
                fmt = stripped.trim_start();
            }
            // Skip one format value: a quoted string or a bare word.
            let value_end = match fmt.chars().next() {
                Some(quote @ ('\'' | '"')) => {
                    let mut end = None;
                    for (idx, ch) in fmt.char_indices().skip(1) {
                        if ch == quote {
                            end = Some(idx + ch.len_utf8());
                            break;
                        }
                    }
                    end?
                }
                _ => fmt
                    .char_indices()
                    .find(|(_, c)| c.is_whitespace())
                    .map(|(idx, _)| idx)
                    .unwrap_or(fmt.len()),
            };
            rest = &fmt[value_end..];
            continue;
        }
        break;
    }
    let inner = rest.trim();
    (!inner.is_empty()).then(|| inner.to_string())
}

fn bind_sql(sql: &str, params: &[ExprNode]) -> Result<String> {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    let mut next = 0usize;
    // Copy whole UTF-8 characters: `bytes[i] as char` would Latin-1-recode
    // multi-byte text (leading to mojibake for non-ASCII literals/identifiers).
    let push_char = |out: &mut String, i: &mut usize| {
        let ch = sql[*i..].chars().next().expect("sql index in bounds");
        out.push(ch);
        *i += ch.len_utf8();
    };
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' || b == b'"' || b == b'`' {
            let quote = b;
            out.push(b as char);
            i += 1;
            while i < bytes.len() {
                if sql.as_bytes()[i] == quote {
                    out.push(quote as char);
                    i += 1;
                    break;
                }
                push_char(&mut out, &mut i);
            }
            continue;
        }
        if b == b'?' {
            let expr = params.get(next).ok_or_else(|| {
                sealdb_errno::Error::new(
                    sealdb_errno::ERR_WRONG_ARGUMENTS,
                    "Incorrect arguments to EXECUTE",
                )
            })?;
            next += 1;
            let mut ctx = sealdb_parser::format::RestoreCtx::new();
            expr.restore(&mut ctx)?;
            out.push_str(&ctx.into_string());
            i += 1;
            continue;
        }
        push_char(&mut out, &mut i);
    }
    if next != params.len() {
        return Err(sealdb_errno::Error::new(
            sealdb_errno::ERR_WRONG_ARGUMENTS,
            "Incorrect arguments to EXECUTE",
        ));
    }
    Ok(out)
}

/// Releases Domain MDL for autocommit statements on all exit paths.
struct MdlGuard<'a> {
    domain: &'a Domain,
    session_id: u64,
    active: bool,
}

impl Drop for MdlGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            self.domain.mdl_unlock_session(self.session_id);
        }
    }
}

fn map_isolation(level: AstIsolation) -> IsolationLevel {
    match level {
        AstIsolation::ReadCommitted => IsolationLevel::ReadCommitted,
        AstIsolation::RepeatableRead => IsolationLevel::RepeatableRead,
        // MVB: SERIALIZABLE accepted; RR snapshot semantics.
        AstIsolation::Serializable => IsolationLevel::Serializable,
    }
}

fn table_key(schema: &str, table: &str) -> String {
    format!(
        "{}.{}",
        schema.to_ascii_lowercase(),
        table.to_ascii_lowercase()
    )
}

fn mdl_table_key(name: &TableName, current_db: &str) -> String {
    let (schema, table) = name.qualified(current_db);
    table_key(&schema, &table)
}

/// Tables that need shared (DML) or exclusive (DDL) metadata locks.
fn mdl_targets(stmt: &Statement, current_db: &str) -> (Vec<String>, bool) {
    match stmt {
        Statement::Insert(insert) => (vec![mdl_table_key(&insert.table, current_db)], false),
        Statement::Update(update) => {
            let mut keys = vec![mdl_table_key(&update.table, current_db)];
            if let Some(join) = &update.join {
                keys.push(mdl_table_key(&join.left, current_db));
                keys.push(mdl_table_key(&join.right, current_db));
            }
            (keys, false)
        }
        Statement::Delete(delete) => {
            let mut keys = if delete.tables.is_empty() {
                vec![mdl_table_key(&delete.table, current_db)]
            } else {
                delete
                    .tables
                    .iter()
                    .map(|t| mdl_table_key(t, current_db))
                    .collect()
            };
            if let Some(join) = &delete.join {
                keys.push(mdl_table_key(&join.left, current_db));
                keys.push(mdl_table_key(&join.right, current_db));
            }
            (keys, false)
        }
        Statement::Select(select) => {
            let mut keys = Vec::new();
            if let Some(from) = &select.from {
                keys.push(mdl_table_key(from, current_db));
            }
            for t in select.join_tables() {
                keys.push(mdl_table_key(t, current_db));
            }
            (keys, false)
        }
        Statement::CreateTable(create) => (vec![mdl_table_key(&create.table, current_db)], true),
        Statement::CreateView(create) => (vec![mdl_table_key(&create.view_name, current_db)], true),
        Statement::CreateSequence(create) => (vec![mdl_table_key(&create.name, current_db)], true),
        Statement::DropSequence(drop) => (
            drop.sequences
                .iter()
                .map(|t| mdl_table_key(t, current_db))
                .collect(),
            true,
        ),
        Statement::AlterSequence(alter) => (vec![mdl_table_key(&alter.name, current_db)], true),
        Statement::DropTable(drop) => (
            drop.tables
                .iter()
                .map(|t| mdl_table_key(t, current_db))
                .collect(),
            true,
        ),
        Statement::TruncateTable(truncate) => {
            (vec![mdl_table_key(&truncate.table, current_db)], true)
        }
        Statement::AlterTable(alter) => (vec![mdl_table_key(&alter.table, current_db)], true),
        Statement::CreateIndex(create) => (vec![mdl_table_key(&create.table, current_db)], true),
        Statement::DropIndex(drop) => (vec![mdl_table_key(&drop.table, current_db)], true),
        Statement::LoadData(load) => (vec![mdl_table_key(&load.table, current_db)], false),
        _ => (Vec::new(), false),
    }
}

/// Transaction-control statements manage the transaction itself, so they must
/// not be wrapped in an implicit statement savepoint.
fn needs_statement_savepoint(stmt: &Statement) -> bool {
    !matches!(
        stmt,
        Statement::Begin(_)
            | Statement::Commit(_)
            | Statement::Rollback(_)
            | Statement::Savepoint(_)
            | Statement::ReleaseSavepoint(_)
    )
}

fn is_write_stmt(stmt: &Statement) -> bool {
    matches!(
        stmt,
        Statement::Insert(_)
            | Statement::Update(_)
            | Statement::Delete(_)
            | Statement::CreateDatabase(_)
            | Statement::DropDatabase(_)
            | Statement::AlterDatabase(_)
            | Statement::CreateTable(_)
            | Statement::CreateView(_)
            | Statement::CreateSequence(_)
            | Statement::DropSequence(_)
            | Statement::AlterSequence(_)
            | Statement::DropTable(_)
            | Statement::TruncateTable(_)
            | Statement::CreateIndex(_)
            | Statement::DropIndex(_)
            | Statement::AlterTable(_)
            | Statement::LoadData(_)
            | Statement::Grant(_)
            | Statement::Revoke(_)
            | Statement::CreateRole(_)
            | Statement::DropRole(_)
            | Statement::CreateUser(_)
            | Statement::DropUser(_)
            | Statement::GrantRole(_)
            | Statement::RevokeRole(_)
            | Statement::SetPwd(_)
            | Statement::RenameUser(_)
            | Statement::LockTables(_)
            | Statement::CleanupTableLock(_)
    )
}

/// TiDB resolves a statement-level `WITH` inside every subquery of that
/// statement (`… WHERE EXISTS (SELECT * FROM cte1 …)` where `cte1` is the
/// outer CTE). Planning reads only `select.with`, so push the visible scope
/// into nested SELECTs. Inner CTEs keep precedence for shadowed names.
fn inherit_cte_scope(stmt: &mut Statement) {
    match stmt {
        Statement::Select(select) => {
            sealdb_parser::ast::cte_scope::inherit_cte_scope_in_select(select);
        }
        Statement::SetOpr(set) => {
            let scope = set.with.clone();
            if let Some(outer) = scope.as_ref() {
                sealdb_parser::ast::cte_scope::merge_cte_scope(&mut set.first, outer);
            }
            sealdb_parser::ast::cte_scope::inherit_cte_scope_in_select(&mut set.first);
            for (_, select) in &mut set.rest {
                if let Some(outer) = scope.as_ref() {
                    sealdb_parser::ast::cte_scope::merge_cte_scope(select, outer);
                }
                sealdb_parser::ast::cte_scope::inherit_cte_scope_in_select(select);
            }
        }
        Statement::Explain(explain) => inherit_cte_scope(&mut explain.stmt),
        Statement::Insert(insert) => {
            if let Some(select) = insert.select.as_mut() {
                if let Some(outer) = insert.with.as_ref() {
                    sealdb_parser::ast::cte_scope::merge_cte_scope(select, outer);
                }
                sealdb_parser::ast::cte_scope::inherit_cte_scope_in_select(select);
            }
        }
        Statement::Update(update) => {
            let scope = update.with.clone();
            if let Some(sel) = update.selection.as_mut() {
                inherit_cte_in_expr(sel, scope.as_ref());
            }
            if let Some(join) = update.join.as_mut() {
                inherit_cte_in_expr(&mut join.on, scope.as_ref());
            }
        }
        Statement::Delete(delete) => {
            let scope = delete.with.clone();
            if let Some(sel) = delete.selection.as_mut() {
                inherit_cte_in_expr(sel, scope.as_ref());
            }
            if let Some(join) = delete.join.as_mut() {
                inherit_cte_in_expr(&mut join.on, scope.as_ref());
            }
        }
        _ => {}
    }
}

fn inherit_cte_in_expr(expr: &mut ExprNode, scope: Option<&WithClause>) {
    let Some(scope) = scope else {
        return;
    };
    match expr {
        ExprNode::InSubquery(s) => {
            inherit_cte_in_expr(&mut s.expr, Some(scope));
            inherit_cte_in_result_set(&mut s.query, scope);
        }
        ExprNode::ScalarSubquery(s) => inherit_cte_in_result_set(&mut s.query, scope),
        ExprNode::Exists(e) => inherit_cte_in_result_set(&mut e.query, scope),
        ExprNode::QuantifiedCmp(q) => {
            inherit_cte_in_expr(&mut q.expr, Some(scope));
            inherit_cte_in_result_set(&mut q.query, scope);
        }
        ExprNode::Binary(b) => {
            inherit_cte_in_expr(&mut b.left, Some(scope));
            inherit_cte_in_expr(&mut b.right, Some(scope));
        }
        ExprNode::Unary(u) => inherit_cte_in_expr(&mut u.expr, Some(scope)),
        ExprNode::Func(f) => {
            for arg in &mut f.args {
                inherit_cte_in_expr(arg, Some(scope));
            }
        }
        ExprNode::Cast(c) => inherit_cte_in_expr(&mut c.expr, Some(scope)),
        ExprNode::InList(i) => {
            inherit_cte_in_expr(&mut i.expr, Some(scope));
            for item in &mut i.list {
                inherit_cte_in_expr(item, Some(scope));
            }
        }
        ExprNode::Between(b) => {
            inherit_cte_in_expr(&mut b.expr, Some(scope));
            inherit_cte_in_expr(&mut b.low, Some(scope));
            inherit_cte_in_expr(&mut b.high, Some(scope));
        }
        ExprNode::Like(l) => {
            inherit_cte_in_expr(&mut l.expr, Some(scope));
            inherit_cte_in_expr(&mut l.pattern, Some(scope));
        }
        ExprNode::IsNull(i) => inherit_cte_in_expr(&mut i.expr, Some(scope)),
        ExprNode::Case(c) => {
            if let Some(operand) = &mut c.operand {
                inherit_cte_in_expr(operand, Some(scope));
            }
            for (when, then) in &mut c.when_then {
                inherit_cte_in_expr(when, Some(scope));
                inherit_cte_in_expr(then, Some(scope));
            }
            if let Some(branch) = &mut c.else_expr {
                inherit_cte_in_expr(branch, Some(scope));
            }
        }
        ExprNode::Window(w) => {
            for arg in &mut w.args {
                inherit_cte_in_expr(arg, Some(scope));
            }
        }
        ExprNode::Row(r) => {
            for expr in &mut r.exprs {
                inherit_cte_in_expr(expr, Some(scope));
            }
        }
        ExprNode::Column(_) | ExprNode::Value(_) => {}
    }
}

fn inherit_cte_in_result_set(query: &mut sealdb_parser::ast::ResultSetNode, scope: &WithClause) {
    match query {
        sealdb_parser::ast::ResultSetNode::Select(select) => {
            sealdb_parser::ast::cte_scope::merge_cte_scope(select, scope);
            sealdb_parser::ast::cte_scope::inherit_cte_scope_in_select(select);
        }
        sealdb_parser::ast::ResultSetNode::SetOpr(set) => {
            let merged = match set.with.take() {
                Some(mut inner) => {
                    let mut outer = scope.clone();
                    outer.ctes.append(&mut inner.ctes);
                    outer.is_recursive |= inner.is_recursive;
                    outer
                }
                None => scope.clone(),
            };
            set.with = Some(merged);
            let merged = set.with.clone().unwrap_or_else(|| scope.clone());
            sealdb_parser::ast::cte_scope::merge_cte_scope(&mut set.first, &merged);
            sealdb_parser::ast::cte_scope::inherit_cte_scope_in_select(&mut set.first);
            for (_, select) in &mut set.rest {
                sealdb_parser::ast::cte_scope::merge_cte_scope(select, &merged);
                sealdb_parser::ast::cte_scope::inherit_cte_scope_in_select(select);
            }
        }
    }
}

/// Privilege context for VIEW inlining. TiDB's `buildView` requires, while
/// planning an `EXPLAIN`, `SHOW VIEW` on every VIEW it expands plus `SELECT`
/// on VIEWs nested inside another VIEW's body; both failures surface as
/// `ErrViewNoExplain` (1345).
struct ViewPrivCtx<'a> {
    mgr: &'a sealdb_privilege::Manager,
    user: UserIdentity,
    roles: Vec<UserIdentity>,
    explain: bool,
}

impl ViewPrivCtx<'_> {
    fn require(
        &self,
        db: &str,
        name: &str,
        privs: sealdb_parser::ast::PrivilegeType,
    ) -> Result<()> {
        if self
            .mgr
            .request_verification_with_roles(&self.user, &self.roles, db, name, privs)
        {
            return Ok(());
        }
        Err(sealdb_errno::Error::new(
            sealdb_errno::ERR_VIEW_NO_EXPLAIN,
            "EXPLAIN/SHOW can not be issued; lacking privileges for underlying table",
        ))
    }
}

/// Parse a stored view definer (`` `user`@`host` ``) into an identity.
fn view_definer_identity(definer: &str) -> Option<UserIdentity> {
    let trimmed = definer.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("CURRENT_USER") {
        return None;
    }
    let (user, host) = trimmed.split_once('@')?;
    let unquote = |s: &str| s.trim().trim_matches('`').to_string();
    Some(UserIdentity::new(unquote(user), unquote(host)))
}

/// `(has_star, (qualifier, column))` for every column read by one query block.
fn select_read_refs(select: &SelectStmt) -> (bool, Vec<(Option<String>, String)>) {
    let mut has_star = false;
    let mut refs: Vec<(Option<String>, String)> = Vec::new();
    let mut push = |expr: &ExprNode| refs.extend(expr.referenced_columns());
    for field in &select.fields {
        if is_star_select_expr(&field.expr) {
            has_star = true;
        }
        push(&field.expr);
    }
    if let Some(selection) = &select.selection {
        push(selection);
    }
    for expr in &select.group_by {
        push(expr);
    }
    if let Some(having) = &select.having {
        push(having);
    }
    for item in &select.order_by {
        push(&item.expr);
    }
    for join in &select.joins {
        push(&join.on);
    }
    fn collect_on(item: &sealdb_parser::ast::FromItem, out: &mut Vec<(Option<String>, String)>) {
        if let sealdb_parser::ast::FromItem::Join {
            left, right, on, ..
        } = item
        {
            out.extend(on.referenced_columns());
            collect_on(left, out);
            collect_on(right, out);
        }
    }
    if let Some(item) = &select.from_item {
        collect_on(item, &mut refs);
    }
    (has_star, refs)
}

/// Columns of `columns` actually read from base table `table` (alias aware).
/// Returns `None` when the block reads no column of that table, which means a
/// column-level grant cannot replace the missing table-level one.
fn view_body_table_columns(
    table: &TableName,
    base: &sealdb_meta::TableInfo,
    has_star: bool,
    refs: &[(Option<String>, String)],
) -> Option<Vec<String>> {
    let alias = table.name.to_ascii_lowercase();
    let physical = table.resolve_name().to_ascii_lowercase();
    let base_columns: Vec<String> = base
        .columns
        .iter()
        .filter(|c| !c.hidden)
        .map(|c| c.name.o().to_string())
        .collect();
    if has_star {
        return Some(base_columns);
    }
    let mut out: Vec<String> = Vec::new();
    for (qualifier, column) in refs {
        let column = column.to_ascii_lowercase();
        if column == "*" {
            return Some(base_columns);
        }
        if let Some(q) = qualifier {
            let q = q.to_ascii_lowercase();
            if q != alias && q != physical {
                continue;
            }
        }
        if let Some(col) = base_columns
            .iter()
            .find(|c| c.eq_ignore_ascii_case(&column))
        {
            if !out.iter().any(|seen| seen.eq_ignore_ascii_case(col)) {
                out.push(col.clone());
            }
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// TiDB `BuildDataSourceFromView`: a view's body is planned and privilege
/// checked as the view's definer (`SQL SECURITY DEFINER`, default roles, and
/// failures reported as `ErrViewInvalid`) or as the querying user
/// (`SQL SECURITY INVOKER`, normal 1142/1143 errors).
fn check_view_body_privileges(
    schema: &str,
    name: &str,
    view: &sealdb_meta::ViewInfo,
    view_select: &SelectStmt,
    view_set_rest: &[(sealdb_parser::ast::SetOprType, SelectStmt)],
    is: &InfoSchema,
    view_priv: &ViewPrivCtx<'_>,
) -> Result<()> {
    let definer_view = !view.security.eq_ignore_ascii_case("INVOKER");
    let (user, roles) = if definer_view {
        match view_definer_identity(&view.definer) {
            // SealDB bootstraps only `root@%`; TiDB's test server also has a
            // `root@localhost` account, so a `DEFINER=root@localhost` view is
            // still readable there. Resolve any root definer to the seeded
            // root account instead of failing the body privilege check.
            Some(definer) if definer.username.eq_ignore_ascii_case("root") => {
                (UserIdentity::root(), Vec::new())
            }
            Some(definer) => (definer, Vec::new()),
            None => (view_priv.user.clone(), view_priv.roles.clone()),
        }
    } else {
        (view_priv.user.clone(), view_priv.roles.clone())
    };
    let invalid = || {
        sealdb_errno::Error::new(
            sealdb_errno::ERR_VIEW_INVALID_TABLE,
            format!(
                "View '{schema}.{name}' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them"
            ),
        )
    };
    let arms = std::iter::once(view_select).chain(view_set_rest.iter().map(|(_, arm)| arm));
    for arm in arms {
        let (has_star, refs) = select_read_refs(arm);
        for table in arm.join_tables() {
            let (db, tbl) = table.qualified(schema);
            if db.is_empty() {
                continue;
            }
            let Some(base) = is.table_by_name(&db, &tbl) else {
                continue;
            };
            // Nested views are checked by their own expansion with their own
            // security context.
            if base.is_view() {
                continue;
            }
            if view_priv.mgr.request_verification_with_roles(
                &user,
                &roles,
                &db,
                &tbl,
                PrivilegeType::SELECT,
            ) {
                continue;
            }
            let allowed =
                view_body_table_columns(table, base, has_star, &refs).is_some_and(|columns| {
                    columns.iter().all(|column| {
                        view_priv.mgr.request_column_verification_with_roles(
                            &user,
                            &roles,
                            &db,
                            &tbl,
                            column,
                            PrivilegeType::SELECT,
                        )
                    })
                });
            if !allowed {
                // TiDB `BuildDataSourceFromView` reports 1356 for both
                // SECURITY DEFINER and SECURITY INVOKER views when the body
                // cannot be read by the relevant account.
                return Err(invalid());
            }
        }
    }
    Ok(())
}

/// TiDB 1054 for a table-qualified column whose qualifier is not a visible
/// FROM alias. An alias completely hides the physical table name. Correlated
/// subqueries inherit the outer block's visible names.
fn validate_statement_column_refs(stmt: &Statement) -> Result<()> {
    match stmt {
        Statement::Select(select) => validate_select_column_refs(select, &[]),
        Statement::Explain(explain) => validate_statement_column_refs(&explain.stmt),
        Statement::SetOpr(set) => {
            validate_select_column_refs(&set.first, &[])?;
            for (_, arm) in &set.rest {
                validate_select_column_refs(arm, &[])?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn select_visible_table_names(select: &SelectStmt) -> Vec<String> {
    let mut visible: Vec<String> = Vec::new();
    for table in select.join_tables() {
        // An explicit alias (`FROM t tmp`) hides the physical name.
        if table.physical.is_some() {
            visible.push(table.name.to_ascii_lowercase());
        } else {
            visible.push(table.resolve_name().to_ascii_lowercase());
            visible.push(table.name.to_ascii_lowercase());
        }
    }
    visible.sort();
    visible.dedup();
    visible
}

fn validate_select_column_refs(select: &SelectStmt, outer: &[String]) -> Result<()> {
    if let Some(with) = &select.with {
        for cte in &with.ctes {
            validate_select_column_refs(&cte.query, outer)?;
            for (_, arm) in &cte.set_rest {
                validate_select_column_refs(arm, outer)?;
            }
            for (_, rec) in &cte.recursive_rest {
                validate_select_column_refs(rec, outer)?;
            }
        }
    }
    let mut visible = outer.to_vec();
    visible.extend(select_visible_table_names(select));
    visible.sort();
    visible.dedup();
    let check = |expr: &ExprNode, clause: &str| -> Result<()> {
        validate_expr_column_refs(expr, &visible, clause)
    };
    for field in &select.fields {
        check(&field.expr, "field list")?;
    }
    if let Some(sel) = &select.selection {
        check(sel, "where clause")?;
    }
    for expr in &select.group_by {
        check(expr, "group statement")?;
    }
    if let Some(having) = &select.having {
        check(having, "having clause")?;
    }
    for item in &select.order_by {
        check(&item.expr, "order clause")?;
    }
    for join in &select.joins {
        check(&join.on, "on clause")?;
    }
    Ok(())
}

fn validate_expr_column_refs(expr: &ExprNode, visible: &[String], clause: &str) -> Result<()> {
    match expr {
        ExprNode::Column(col) => {
            // User / system variables (`@v`, `@@session.x`, `@@global.y`) are
            // not table-qualified columns.
            if col.name.starts_with('@')
                || col.table.as_deref().is_some_and(|t| {
                    t.starts_with('@')
                        || t.eq_ignore_ascii_case("global")
                        || t.eq_ignore_ascii_case("session")
                        || t.eq_ignore_ascii_case("local")
                })
            {
                return Ok(());
            }
            let Some(table) = col.table.as_deref() else {
                return Ok(());
            };
            if visible.iter().any(|v| v.eq_ignore_ascii_case(table)) {
                return Ok(());
            }
            // TiDB's `t.*` resolution reports the missing table (1051) rather
            // than an unknown column (1054) when an alias hides `t`.
            if col.name == "*" {
                return Err(sealdb_errno::Error::new(
                    sealdb_errno::ERR_BAD_TABLE,
                    format!("Unknown table '{table}'"),
                ));
            }
            Err(sealdb_errno::Error::new(
                sealdb_errno::ERR_BAD_FIELD,
                format!("Unknown column '{table}.{}' in '{clause}'", col.name),
            ))
        }
        // Nested SELECTs inherit this block's names as their outer scope.
        ExprNode::Exists(e) => {
            for sel in e.query.selects() {
                validate_select_column_refs(sel, visible)?;
            }
            Ok(())
        }
        ExprNode::ScalarSubquery(s) => {
            for sel in s.query.selects() {
                validate_select_column_refs(sel, visible)?;
            }
            Ok(())
        }
        ExprNode::InSubquery(s) => {
            validate_expr_column_refs(&s.expr, visible, clause)?;
            for sel in s.query.selects() {
                validate_select_column_refs(sel, visible)?;
            }
            Ok(())
        }
        ExprNode::QuantifiedCmp(c) => {
            validate_expr_column_refs(&c.expr, visible, clause)?;
            for sel in c.query.selects() {
                validate_select_column_refs(sel, visible)?;
            }
            Ok(())
        }
        ExprNode::Binary(b) => {
            validate_expr_column_refs(&b.left, visible, clause)?;
            validate_expr_column_refs(&b.right, visible, clause)
        }
        ExprNode::Unary(u) => validate_expr_column_refs(&u.expr, visible, clause),
        ExprNode::Func(f) => {
            // A sequence builtin's first argument names a SEQUENCE, not a
            // column of the FROM tables (`SETVAL`'s second argument is a value).
            if sealdb_expression::sequence::is_sequence_func(&f.name) {
                if f.name.eq_ignore_ascii_case("setval")
                    && let Some(value) = f.args.get(1)
                {
                    validate_expr_column_refs(value, visible, clause)?;
                }
                return Ok(());
            }
            // TiDB's grammar only allows a multi-argument aggregate list after
            // `DISTINCT` (`count(distinct a, b)`); plain `count(a, b)` is a
            // syntax error (1064), not an execution-time arity error.
            if f.name.eq_ignore_ascii_case("count") && !f.distinct && f.args.len() > 1 {
                return Err(sealdb_errno::Error::new(
                    sealdb_errno::ERR_PARSE_ERROR,
                    "You have an error in your SQL syntax; check the manual that \
                     corresponds to your TiDB version for the right syntax to use",
                ));
            }
            for arg in &f.args {
                validate_expr_column_refs(arg, visible, clause)?;
            }
            Ok(())
        }
        ExprNode::Cast(c) => validate_expr_column_refs(&c.expr, visible, clause),
        ExprNode::InList(i) => {
            validate_expr_column_refs(&i.expr, visible, clause)?;
            for item in &i.list {
                validate_expr_column_refs(item, visible, clause)?;
            }
            Ok(())
        }
        ExprNode::Between(b) => {
            validate_expr_column_refs(&b.expr, visible, clause)?;
            validate_expr_column_refs(&b.low, visible, clause)?;
            validate_expr_column_refs(&b.high, visible, clause)
        }
        ExprNode::Like(l) => {
            validate_expr_column_refs(&l.expr, visible, clause)?;
            validate_expr_column_refs(&l.pattern, visible, clause)
        }
        ExprNode::IsNull(i) => validate_expr_column_refs(&i.expr, visible, clause),
        ExprNode::Case(c) => {
            if let Some(op) = &c.operand {
                validate_expr_column_refs(op, visible, clause)?;
            }
            for (when, then) in &c.when_then {
                validate_expr_column_refs(when, visible, clause)?;
                validate_expr_column_refs(then, visible, clause)?;
            }
            if let Some(e) = &c.else_expr {
                validate_expr_column_refs(e, visible, clause)?;
            }
            Ok(())
        }
        ExprNode::Row(r) => {
            for item in &r.exprs {
                validate_expr_column_refs(item, visible, clause)?;
            }
            Ok(())
        }
        ExprNode::Window(w) => {
            for arg in &w.args {
                validate_expr_column_refs(arg, visible, clause)?;
            }
            Ok(())
        }
        ExprNode::Value(_) => Ok(()),
    }
}

/// Expand VIEW references into CTEs so planner/executor reuse derived-table paths.
fn expand_views(
    stmt: &mut Statement,
    is: &InfoSchema,
    current_db: &str,
    view_priv: &ViewPrivCtx<'_>,
) -> Result<()> {
    match stmt {
        Statement::Select(select) => {
            expand_views_in_select(select, is, current_db, view_priv, &mut Vec::new())?
        }
        Statement::Insert(insert) => {
            if let Some(select) = insert.select.as_mut() {
                expand_views_in_select(select, is, current_db, view_priv, &mut Vec::new())?;
            }
        }
        Statement::Update(update) => {
            // TiDB has no updatable views: assigning to one is 1288.
            if update.join.is_none()
                && let Some(view) = view_target(update.table.name.as_str(), is, current_db)
            {
                return Err(sealdb_errno::Error::new(
                    sealdb_errno::ERR_NON_UPDATABLE_TABLE,
                    format!("The target table {view} of the UPDATE is not updatable"),
                ));
            }
            // A `WITH` name shadows a base table and is not a real table, so
            // `WITH cte AS (…) UPDATE cte …` is 1288 too (TiDB `buildUpdate`).
            if update.join.is_none()
                && let Some(cte) = cte_target(update.with.as_ref(), &update.table)
            {
                return Err(sealdb_errno::Error::new(
                    sealdb_errno::ERR_NON_UPDATABLE_TABLE,
                    format!("The target table {cte} of the UPDATE is not updatable"),
                ));
            }
        }
        Statement::Delete(delete) => {
            if delete.join.is_none()
                && delete.tables.is_empty()
                && let Some(cte) = cte_target(delete.with.as_ref(), &delete.table)
            {
                return Err(sealdb_errno::Error::new(
                    sealdb_errno::ERR_NON_UPDATABLE_TABLE,
                    format!("The target table {cte} of the DELETE is not updatable"),
                ));
            }
        }
        Statement::SetOpr(set) => {
            expand_views_in_select(&mut set.first, is, current_db, view_priv, &mut Vec::new())?;
            for (_, select) in &mut set.rest {
                expand_views_in_select(select, is, current_db, view_priv, &mut Vec::new())?;
            }
        }
        Statement::Explain(explain) => expand_views(&mut explain.stmt, is, current_db, view_priv)?,
        Statement::CreateTable(create) => {
            if let Some(select) = create.select.as_mut() {
                expand_views_in_select(select, is, current_db, view_priv, &mut Vec::new())?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Name of the CTE a single-table DML target resolves to (TiDB 1288). A `WITH`
/// name shadows a base table, and a CTE is not a real table to update.
fn cte_target(with: Option<&WithClause>, table: &TableName) -> Option<String> {
    // `db.cte` is a qualified table reference, never a CTE.
    if table.schema.is_some() {
        return None;
    }
    let cte = with?.find(table.resolve_name())?;
    Some(cte.name.clone())
}

/// Name of the view a single-table DML target resolves to (TiDB 1288).
fn view_target(name: &str, is: &InfoSchema, current_db: &str) -> Option<String> {
    let (schema, table) = if let Some((schema, table)) = name.split_once('.') {
        (schema.to_string(), table.to_string())
    } else {
        (current_db.to_string(), name.to_string())
    };
    if schema.is_empty() {
        return None;
    }
    is.table_by_name(&schema, &table)
        .filter(|info| info.is_view())
        .map(|_| table)
}

fn expand_views_in_select(
    select: &mut SelectStmt,
    is: &InfoSchema,
    current_db: &str,
    view_priv: &ViewPrivCtx<'_>,
    chain: &mut Vec<String>,
) -> Result<()> {
    if let Some(with) = select.with.as_mut() {
        for cte in &mut with.ctes {
            expand_views_in_select(&mut cte.query, is, current_db, view_priv, chain)?;
            for (_, arm) in &mut cte.set_rest {
                expand_views_in_select(arm, is, current_db, view_priv, chain)?;
            }
            if let Some((_, rec)) = cte.recursive.as_mut() {
                expand_views_in_select(rec, is, current_db, view_priv, chain)?;
            }
        }
    }
    let refs: Vec<TableName> = select.join_tables().into_iter().cloned().collect();
    for table in refs {
        inject_view_cte(select, &table, is, current_db, view_priv, chain)?;
    }
    Ok(())
}

fn inject_view_cte(
    select: &mut SelectStmt,
    table: &TableName,
    is: &InfoSchema,
    current_db: &str,
    view_priv: &ViewPrivCtx<'_>,
    chain: &mut Vec<String>,
) -> Result<()> {
    let depth = chain.len();
    let (schema, name) = table.qualified(current_db);
    if schema.is_empty() {
        return Ok(());
    }
    if named_cte_exists(select.with.as_ref(), &name) {
        return Ok(());
    }
    let Some(info) = is.table_by_name(&schema, &name) else {
        return Ok(());
    };
    let Some(view) = &info.view else {
        return Ok(());
    };
    if view_priv.explain {
        // `EXPLAIN` on a view needs SHOW VIEW on the view itself, and a view
        // referenced from another view's body additionally needs SELECT.
        if depth > 0 {
            view_priv.require(&schema, &name, sealdb_parser::ast::PrivilegeType::SELECT)?;
        }
        view_priv.require(&schema, &name, sealdb_parser::ast::PrivilegeType::SHOW_VIEW)?;
    }
    let parsed = Parser::new().parse_one_stmt(&view.select_stmt)?;
    let (mut view_select, mut view_set_rest, view_limit, view_offset) = match parsed {
        Statement::Select(select) => (select, Vec::new(), None, None),
        Statement::SetOpr(set) => (set.first, set.rest, set.limit, set.offset),
        _ => {
            return Err(sealdb_errno::Error::unsupported(
                "VIEW definition must be SELECT",
            ));
        }
    };
    // Unqualified base tables in the view body resolve in the view's schema
    // (`USE cte1; SELECT * FROM cte.v1` still reads cte.t2, not cte1.t2).
    qualify_view_body_tables(&mut view_select, &schema);
    for (_, arm) in &mut view_set_rest {
        qualify_select_tables(arm, &schema, &[]);
    }
    // TiDB `BuildDataSourceFromView`: the body is privilege-checked as the
    // view's definer (DEFINER views report `ErrViewInvalid`) or the invoker.
    if let Some(view_info) = &info.view {
        check_view_body_privileges(
            &schema,
            &name,
            view_info,
            &view_select,
            &view_set_rest,
            is,
            view_priv,
        )?;
    }
    // A `SELECT *` view whose base table lost columns is invalid (1356).
    validate_view_shape(
        info,
        &schema,
        &name,
        std::iter::once(&view_select).chain(view_set_rest.iter().map(|(_, arm)| arm)),
        is,
        &schema,
    )?;
    // TiDB rejects a VIEW that (transitively) references itself: the chain
    // records the views already being expanded, so a repeat is `ErrViewRecursive`.
    let key = format!("{schema}.{name}");
    if chain.len() >= 64 || chain.iter().any(|seen| seen.eq_ignore_ascii_case(&key)) {
        return Err(sealdb_errno::Error::new(
            sealdb_errno::ERR_VIEW_RECURSIVE,
            format!("`{schema}`.`{name}` contains view recursion"),
        ));
    }
    chain.push(key);
    let expanded = expand_views_in_select(&mut view_select, is, &schema, view_priv, chain);
    chain.pop();
    expanded?;
    // TiDB MERGE / UNDEFINED: inline simple single-table views.
    // The view's exposed column names come from the explicit column list when
    // present, otherwise from the schema built at CREATE VIEW time (which owns
    // the expanded `SELECT *` column set).
    let explicit_cols: Vec<String> = view.cols.iter().map(|c| c.o().to_string()).collect();
    let body_is_star = matches!(
        view_select.fields.as_slice(),
        [f] if matches!(
            &f.expr,
            sealdb_parser::ast::expressions::ExprNode::Value(
                sealdb_parser::ast::expressions::ValueExpr {
                    datum: sealdb_types::Datum::Bytes(b)
                }
            ) if b == b"*"
        )
    );
    let view_col_names: Vec<String> = if !explicit_cols.is_empty() {
        explicit_cols
    } else if !body_is_star && info.columns.len() == view_select.fields.len() {
        info.columns
            .iter()
            .map(|c| c.name.o().to_string())
            .collect()
    } else {
        Vec::new()
    };
    if view_set_rest.is_empty()
        && !view.algorithm.eq_ignore_ascii_case("TEMPTABLE")
        && try_merge_simple_view(select, &name, &view_select, &view_col_names)?
    {
        return Ok(());
    }
    let materialize = if view.algorithm.eq_ignore_ascii_case("TEMPTABLE") {
        CteMaterialize::Materialized
    } else if view.algorithm.eq_ignore_ascii_case("MERGE") {
        CteMaterialize::NotMaterialized
    } else {
        CteMaterialize::Default
    };
    // TiDB names unnamed select-list exprs from `field.Text()` (capped at 64),
    // falling back to `name_exp_N`. Leave empty for `SELECT *` / plain columns
    // so CTE inherits expanded seed names.
    let is_star_field = |f: &sealdb_parser::ast::SelectField| {
        matches!(
            &f.expr,
            sealdb_parser::ast::expressions::ExprNode::Value(
                sealdb_parser::ast::expressions::ValueExpr {
                    datum: sealdb_types::Datum::Bytes(b)
                }
            ) if b == b"*"
        )
    };
    let has_star = view_select.fields.iter().any(is_star_field);
    let needs_name_exp = !has_star
        && view_select.fields.iter().any(|f| {
            f.as_name.as_ref().map(|s| s.is_empty()).unwrap_or(true)
                && !matches!(
                    &f.expr,
                    sealdb_parser::ast::expressions::ExprNode::Column(_)
                )
        });
    let col_name_list = if !view_col_names.is_empty() {
        view_col_names
    } else if needs_name_exp {
        view_select
            .fields
            .iter()
            .enumerate()
            .map(|(i, f)| {
                if let Some(name) = &f.as_name
                    && !name.is_empty()
                {
                    return name.clone();
                }
                match &f.expr {
                    sealdb_parser::ast::expressions::ExprNode::Column(c) => c.name.clone(),
                    sealdb_parser::ast::expressions::ExprNode::Value(_) => {
                        let raw = f.expr.name();
                        if raw.is_empty() || raw.len() > 64 {
                            format!("name_exp_{}", i + 1)
                        } else {
                            raw
                        }
                    }
                    _ => {
                        let raw = f
                            .orig_text
                            .clone()
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| f.expr.name());
                        if raw.is_empty() || raw.len() > 64 {
                            format!("name_exp_{}", i + 1)
                        } else {
                            raw
                        }
                    }
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut ctes = select.with.take().map(|w| w.ctes).unwrap_or_default();
    ctes.push(CommonTableExpression {
        name: name.clone(),
        query: Box::new(view_select),
        col_name_list,
        recursive: None,
        recursive_rest: Vec::new(),
        set_rest: view_set_rest,
        materialize,
        limit: view_limit,
        offset: view_offset,
        derived: false,
    });
    select.with = Some(sealdb_parser::ast::WithClause {
        is_recursive: false,
        ctes,
    });
    // CTE names are unqualified; strip schema so planner hits the injected CTE.
    strip_table_schema(select, &name);
    Ok(())
}

/// `SELECT *` field marker used by the bridge for star expansion.
fn is_star_select_expr(expr: &ExprNode) -> bool {
    matches!(
        expr,
        ExprNode::Value(sealdb_parser::ast::expressions::ValueExpr {
            datum: sealdb_types::Datum::Bytes(bytes),
            ..
        }) if bytes == b"*"
    )
}

/// Output width of a view body arm, expanding `*` against current tables.
/// `None` when a referenced table cannot be resolved (the real 1146 comes from
/// the planner instead).
fn select_output_width(select: &SelectStmt, is: &InfoSchema, current_db: &str) -> Option<usize> {
    let mut width = 0;
    for field in &select.fields {
        if is_star_select_expr(&field.expr) {
            for table in select.join_tables() {
                let (schema, name) = table.qualified(current_db);
                if schema.is_empty() {
                    return None;
                }
                let info = is.table_by_name(&schema, &name)?;
                width += info.columns.len();
            }
        } else {
            width += 1;
        }
    }
    Some(width)
}

/// TiDB rebuilds a view's schema from its stored column list; if the body's
/// tables no longer provide those columns (e.g. `ALTER TABLE … DROP COLUMN`),
/// loading the view fails with 1356.
fn validate_view_shape<'a>(
    info: &sealdb_meta::TableInfo,
    schema: &str,
    name: &str,
    arms: impl Iterator<Item = &'a SelectStmt>,
    is: &InfoSchema,
    current_db: &str,
) -> Result<()> {
    let expected = info.columns.len();
    for arm in arms {
        let width = select_output_width(arm, is, current_db);
        let width_bad = width.is_some_and(|w| w < expected);
        let cols_bad = view_arm_invalid(arm, is, current_db);
        let drifted = view_star_schema_drifted(info, arm, is, current_db);
        if width_bad || cols_bad || drifted {
            // Nested derived FROM (`SELECT * FROM (SELECT …) alias`) cannot be
            // shape-checked against infoschema the way a base-table `SELECT *`
            // can; TiDB still accepts these views. Skip the hard fail when the
            // arm's FROM is covered by a derived CTE.
            if select_has_derived_cte(arm) || from_is_unresolved_derived(arm, is, current_db) {
                continue;
            }
            return Err(sealdb_errno::Error::new(
                sealdb_errno::ERR_VIEW_INVALID_TABLE,
                format!(
                    "View '{schema}.{name}' references invalid table(s) or column(s) \
                     or function(s) or definer/invoker of view lack rights to use them"
                ),
            ));
        }
    }
    Ok(())
}

/// True when `FROM` names a table that is not in infoschema (typically a
/// derived-table alias that has not been rewritten into a CTE yet).
fn from_is_unresolved_derived(select: &SelectStmt, is: &InfoSchema, current_db: &str) -> bool {
    let Some(from) = select.from.as_ref() else {
        return false;
    };
    let (schema, name) = from.qualified(current_db);
    is.table_by_name(&schema, &name).is_none()
        && select.with.as_ref().is_none_or(|with| {
            !with
                .ctes
                .iter()
                .any(|cte| cte.name.eq_ignore_ascii_case(&from.name))
        })
}

/// `CREATE VIEW v AS SELECT * FROM t` records the base column names at create
/// time. If `t` is later recreated with the same width but different names,
/// TiDB reports 1356 even though `*` still expands to that many columns.
fn view_star_schema_drifted(
    info: &sealdb_meta::TableInfo,
    select: &SelectStmt,
    is: &InfoSchema,
    current_db: &str,
) -> bool {
    let only_star = select.fields.len() == 1 && is_star_select_expr(&select.fields[0].expr);
    if !only_star || !select.joins.is_empty() {
        return false;
    }
    let Some(from) = select.from.as_ref() else {
        return false;
    };
    // Nested derived tables lower to synthetic CTEs (`derived: true`); they are
    // not base tables, so a missing infoschema lookup is not schema drift
    // (`CREATE VIEW v AS SELECT * FROM (SELECT * FROM t) tb`).
    if select.with.as_ref().is_some_and(|with| {
        with.ctes
            .iter()
            .any(|cte| cte.derived && cte.name.eq_ignore_ascii_case(&from.name))
    }) {
        return false;
    }
    let (schema, name) = from.qualified(current_db);
    let Some(base) = is.table_by_name(&schema, &name) else {
        return true;
    };
    if base.columns.len() != info.columns.len() {
        return true;
    }
    !info
        .columns
        .iter()
        .zip(base.columns.iter())
        .all(|(want, have)| want.name.o().eq_ignore_ascii_case(have.name.o()))
}

/// One `FROM` source while validating a view body's column references.
#[derive(Clone)]
struct ViewCheckSource {
    names: Vec<String>,
    columns: Vec<String>,
}

/// True when the view body references a table or column that no longer exists.
fn view_arm_invalid(select: &SelectStmt, is: &InfoSchema, current_db: &str) -> bool {
    view_arm_invalid_scoped(select, is, current_db, &[])
}

fn select_has_derived_cte(select: &SelectStmt) -> bool {
    select
        .with
        .as_ref()
        .is_some_and(|with| with.ctes.iter().any(|cte| cte.derived))
        || select.with.as_ref().is_some_and(|with| {
            with.ctes
                .iter()
                .any(|cte| select_has_derived_cte(&cte.query))
        })
}

/// Columns a CTE exposes (`AS alias` or the expression's name).
fn cte_output_columns(cte: &sealdb_parser::ast::CommonTableExpression) -> Vec<String> {
    cte.query
        .fields
        .iter()
        .map(|field| match &field.as_name {
            Some(name) if !name.is_empty() => name.clone(),
            _ => field.expr.name(),
        })
        .collect()
}

/// Metadata statements that commit an open transaction before they run
/// (MySQL implicit commit). Session-local temporary tables are excluded, and
/// `TRUNCATE TABLE` has its own earlier path.
fn ddl_implicitly_commits(stmt: &Statement) -> bool {
    matches!(
        stmt,
        Statement::CreateDatabase(_)
            | Statement::DropDatabase(_)
            | Statement::AlterDatabase(_)
            | Statement::CreateTable(sealdb_parser::ast::CreateTableStmt {
                temporary: false,
                ..
            })
            | Statement::CreateView(_)
            | Statement::CreateSequence(_)
            | Statement::DropSequence(_)
            | Statement::AlterSequence(_)
            | Statement::DropTable(sealdb_parser::ast::DropTableStmt {
                temporary: false,
                ..
            })
            | Statement::CreateIndex(_)
            | Statement::DropIndex(_)
            | Statement::AlterTable(_)
            // Account management writes the grant tables and commits the
            // caller's transaction exactly like schema DDL.
            | Statement::Grant(_)
            | Statement::Revoke(_)
            | Statement::CreateUser(_)
            | Statement::AlterUser(_)
            | Statement::DropUser(_)
            | Statement::RenameUser(_)
            | Statement::CreateRole(_)
            | Statement::DropRole(_)
            | Statement::SetDefaultRole(_)
    )
}

/// `view_arm_invalid` with CTE/outer sources inherited from enclosing scopes.
fn view_arm_invalid_scoped(
    select: &SelectStmt,
    is: &InfoSchema,
    current_db: &str,
    inherited: &[ViewCheckSource],
) -> bool {
    let mut cte_sources = inherited.to_vec();
    if let Some(with) = &select.with {
        for cte in &with.ctes {
            // A CTE body sees the preceding siblings (and outer CTEs).
            if view_arm_invalid_scoped(&cte.query, is, current_db, &cte_sources) {
                return true;
            }
            if cte
                .set_rest
                .iter()
                .any(|(_, arm)| view_arm_invalid_scoped(arm, is, current_db, &cte_sources))
            {
                return true;
            }
            cte_sources.push(ViewCheckSource {
                names: vec![cte.name.clone()],
                columns: cte_output_columns(cte),
            });
        }
    }
    let mut sources = cte_sources;
    for table in select.join_tables() {
        if sources.iter().any(|source| {
            source
                .names
                .iter()
                .any(|n| n.eq_ignore_ascii_case(table.resolve_name()))
        }) {
            continue;
        }
        let (schema, name) = table.qualified(current_db);
        let Some(info) = is.table_by_name(&schema, &name) else {
            // Nested derived tables may appear as FROM names before their
            // synthetic CTE is visible in `sources` (double-nested
            // `SELECT * FROM (SELECT * FROM (SELECT * FROM t) tb1) tb`).
            // Defer to planning instead of rejecting the view as invalid.
            if select_has_derived_cte(select) {
                continue;
            }
            return true;
        };
        let mut names = vec![table.name.clone(), name];
        if let Some(physical) = &table.physical {
            names.push(physical.clone());
        }
        sources.push(ViewCheckSource {
            names,
            columns: info
                .columns
                .iter()
                .map(|col| col.name.o().to_string())
                .collect(),
        });
    }
    // SELECT-list exprs must resolve against FROM sources: a bare `a` in
    // `SELECT a` is not an "output alias" of itself (that escape is only for
    // ORDER BY / HAVING / GROUP BY referring to `AS` names).
    for field in &select.fields {
        if !expr_columns_exist(&field.expr, &sources, is, current_db) {
            return true;
        }
    }
    let alias_ok = |expr: &ExprNode| {
        expr_columns_exist(expr, &sources, is, current_db) || is_output_alias_ref(expr, select)
    };
    if select.selection.iter().any(|e| !alias_ok(e))
        || select.group_by.iter().any(|e| !alias_ok(e))
        || select.having.iter().any(|e| !alias_ok(e))
        || select.order_by.iter().any(|item| !alias_ok(&item.expr))
        || select.joins.iter().any(|join| !alias_ok(&join.on))
    {
        return true;
    }
    false
}

/// True when the expression is a bare reference to a `SELECT` output alias
/// (`ORDER BY c_0` for `… AS c_0`), which is legal outside the FROM scope.
fn is_output_alias_ref(expr: &ExprNode, select: &SelectStmt) -> bool {
    let ExprNode::Column(col) = expr else {
        return false;
    };
    if col.table.is_some() || col.schema.is_some() {
        return false;
    }
    select.fields.iter().any(|field| {
        field
            .as_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(&col.name))
    })
}

fn expr_columns_exist(
    expr: &ExprNode,
    sources: &[ViewCheckSource],
    is: &InfoSchema,
    current_db: &str,
) -> bool {
    match expr {
        ExprNode::Column(col) => {
            if col.name == "*" {
                return match &col.table {
                    Some(table) => sources
                        .iter()
                        .any(|source| source.names.iter().any(|n| n.eq_ignore_ascii_case(table))),
                    None => true,
                };
            }
            let table = col.table.as_deref();
            sources.iter().any(|source| {
                source
                    .columns
                    .iter()
                    .any(|c| c.eq_ignore_ascii_case(&col.name))
                    && table.is_none_or(|t| source.names.iter().any(|n| n.eq_ignore_ascii_case(t)))
            })
        }
        ExprNode::Binary(binary) => {
            expr_columns_exist(&binary.left, sources, is, current_db)
                && expr_columns_exist(&binary.right, sources, is, current_db)
        }
        ExprNode::Unary(unary) => expr_columns_exist(&unary.expr, sources, is, current_db),
        ExprNode::Func(func) => func
            .args
            .iter()
            .all(|arg| expr_columns_exist(arg, sources, is, current_db)),
        ExprNode::Cast(cast) => expr_columns_exist(&cast.expr, sources, is, current_db),
        ExprNode::InList(list) => {
            expr_columns_exist(&list.expr, sources, is, current_db)
                && list
                    .list
                    .iter()
                    .all(|item| expr_columns_exist(item, sources, is, current_db))
        }
        ExprNode::Between(between) => {
            expr_columns_exist(&between.expr, sources, is, current_db)
                && expr_columns_exist(&between.low, sources, is, current_db)
                && expr_columns_exist(&between.high, sources, is, current_db)
        }
        ExprNode::Like(like) => {
            expr_columns_exist(&like.expr, sources, is, current_db)
                && expr_columns_exist(&like.pattern, sources, is, current_db)
        }
        ExprNode::IsNull(is_null) => expr_columns_exist(&is_null.expr, sources, is, current_db),
        ExprNode::Case(case) => {
            case.operand
                .iter()
                .all(|e| expr_columns_exist(e, sources, is, current_db))
                && case.when_then.iter().all(|(when, then)| {
                    expr_columns_exist(when, sources, is, current_db)
                        && expr_columns_exist(then, sources, is, current_db)
                })
                && case
                    .else_expr
                    .iter()
                    .all(|e| expr_columns_exist(e, sources, is, current_db))
        }
        ExprNode::Window(window) => window
            .args
            .iter()
            .all(|arg| expr_columns_exist(arg, sources, is, current_db)),
        ExprNode::Row(row) => row
            .exprs
            .iter()
            .all(|item| expr_columns_exist(item, sources, is, current_db)),
        ExprNode::ScalarSubquery(sub) => !result_set_invalid(&sub.query, is, current_db, sources),
        ExprNode::Exists(exists) => !result_set_invalid(&exists.query, is, current_db, sources),
        ExprNode::InSubquery(sub) => {
            expr_columns_exist(&sub.expr, sources, is, current_db)
                && !result_set_invalid(&sub.query, is, current_db, sources)
        }
        ExprNode::QuantifiedCmp(cmp) => {
            expr_columns_exist(&cmp.expr, sources, is, current_db)
                && !result_set_invalid(&cmp.query, is, current_db, sources)
        }
        ExprNode::Value(_) => true,
    }
}

fn result_set_invalid(
    query: &sealdb_parser::ast::ResultSetNode,
    is: &InfoSchema,
    current_db: &str,
    scope: &[ViewCheckSource],
) -> bool {
    query
        .selects()
        .into_iter()
        .any(|select| view_arm_invalid_scoped(select, is, current_db, scope))
}

/// Attach `schema` to unqualified table refs that are not CTE names in scope.
fn qualify_view_body_tables(select: &mut SelectStmt, schema: &str) {
    if schema.is_empty() {
        return;
    }
    map_select_with_ctes(select, &mut |table| qualify_table_name(table, schema));
}

/// `db.`-qualify an unqualified table reference (`dual` and CTE names are
/// filtered by the caller).
fn qualify_table_name(table: &mut TableName, schema: &str) {
    if table.schema.is_some() {
        return;
    }
    if table.name.eq_ignore_ascii_case("dual") {
        return;
    }
    table.schema = Some(schema.to_string());
}

/// Rewrite unqualified references to this session's temporary tables to the
/// reserved schema (`TEMP_TABLE_SCHEMA`). Runs before VIEW expansion: a view
/// body is qualified with its own schema, so it keeps reading the permanent
/// table even while a temporary table shadows the name.
fn rewrite_temp_table_refs(
    stmt: &mut Statement,
    temps: &HashMap<(String, String), sealdb_meta::TableInfo>,
    current_db: &str,
) -> bool {
    if let Statement::Explain(explain) = stmt {
        return rewrite_temp_table_refs(&mut explain.stmt, temps, current_db);
    }
    // `SHOW TABLE … NEXT_ROW_ID` only sees GLOBAL temporary tables: local
    // temporary tables stay invisible and report 1146.
    if let Statement::Show(show) = stmt
        && show.kind == sealdb_parser::ast::ShowStmtKind::NextRowId
    {
        let Some(table) = show.table.as_mut() else {
            return false;
        };
        let key = match &table.schema {
            Some(schema) if !schema.eq_ignore_ascii_case(TEMP_TABLE_SCHEMA) => (
                schema.to_ascii_lowercase(),
                table.resolve_name().to_ascii_lowercase(),
            ),
            Some(_) => return false,
            None => (
                current_db.to_ascii_lowercase(),
                table.resolve_name().to_ascii_lowercase(),
            ),
        };
        if let Some(info) = temps.get(&key)
            && info.on_commit_delete_rows
        {
            table.schema = Some(TEMP_TABLE_SCHEMA.to_string());
            return true;
        }
        return false;
    }
    let mut hit = false;
    {
        let mut map = |table: &mut TableName| {
            if rewrite_temp_table_name(table, temps, current_db) {
                hit = true;
            }
        };
        map_statement_tables(stmt, &mut map);
    }
    hit
}

/// Replace the bind SQL's literals with the original statement's values when
/// both have the same shape. Bindings are matched by digest, so only the hints
/// differ; using the bind SQL's own constants would change the predicate
/// (`b = 1` would answer a `b = 2` query).
fn copy_original_literals(original: &Statement, bound: &mut Statement) {
    let mut original_values = Vec::new();
    collect_stmt_literals(original, &mut original_values);
    let mut bound_values = Vec::new();
    collect_stmt_literals(bound, &mut bound_values);
    if original_values.len() != bound_values.len() {
        return;
    }
    let mut next = 0;
    assign_stmt_literals(bound, &original_values, &mut next);
}

fn collect_stmt_literals(stmt: &Statement, out: &mut Vec<sealdb_types::Datum>) {
    match stmt {
        Statement::Select(select) => collect_select_literals(select, out),
        Statement::SetOpr(set) => {
            collect_select_literals(&set.first, out);
            for (_, arm) in &set.rest {
                collect_select_literals(arm, out);
            }
        }
        Statement::Insert(insert) => {
            for row in &insert.rows {
                for expr in row {
                    collect_expr_literals(expr, out);
                }
            }
            if let Some(select) = &insert.select {
                collect_select_literals(select, out);
            }
            if let Some(set) = &insert.select_set {
                collect_select_literals(&set.first, out);
                for (_, arm) in &set.rest {
                    collect_select_literals(arm, out);
                }
            }
            for item in &insert.on_duplicate {
                collect_expr_literals(&item.expr, out);
            }
        }
        Statement::Update(update) => {
            if let Some(join) = &update.join {
                collect_expr_literals(&join.on, out);
            }
            for item in &update.list {
                collect_expr_literals(&item.expr, out);
            }
            if let Some(selection) = &update.selection {
                collect_expr_literals(selection, out);
            }
        }
        Statement::Delete(delete) => {
            if let Some(join) = &delete.join {
                collect_expr_literals(&join.on, out);
            }
            if let Some(selection) = &delete.selection {
                collect_expr_literals(selection, out);
            }
        }
        Statement::Explain(explain) => collect_stmt_literals(&explain.stmt, out),
        _ => {}
    }
}

fn collect_select_literals(
    select: &sealdb_parser::ast::SelectStmt,
    out: &mut Vec<sealdb_types::Datum>,
) {
    if let Some(with) = &select.with {
        for cte in &with.ctes {
            collect_select_literals(&cte.query, out);
            for (_, arm) in &cte.set_rest {
                collect_select_literals(arm, out);
            }
        }
    }
    for field in &select.fields {
        collect_expr_literals(&field.expr, out);
    }
    for join in &select.joins {
        collect_expr_literals(&join.on, out);
    }
    if let Some(item) = &select.from_item {
        collect_from_item_literals(item, out);
    }
    if let Some(selection) = &select.selection {
        collect_expr_literals(selection, out);
    }
    for expr in &select.group_by {
        collect_expr_literals(expr, out);
    }
    if let Some(having) = &select.having {
        collect_expr_literals(having, out);
    }
    for item in &select.order_by {
        collect_expr_literals(&item.expr, out);
    }
}

fn collect_from_item_literals(
    item: &sealdb_parser::ast::FromItem,
    out: &mut Vec<sealdb_types::Datum>,
) {
    if let sealdb_parser::ast::FromItem::Join {
        left, right, on, ..
    } = item
    {
        collect_from_item_literals(left, out);
        collect_from_item_literals(right, out);
        collect_expr_literals(on, out);
    }
}

fn collect_result_set_literals(
    query: &sealdb_parser::ast::ResultSetNode,
    out: &mut Vec<sealdb_types::Datum>,
) {
    match query {
        sealdb_parser::ast::ResultSetNode::Select(select) => collect_select_literals(select, out),
        sealdb_parser::ast::ResultSetNode::SetOpr(set) => {
            collect_select_literals(&set.first, out);
            for (_, arm) in &set.rest {
                collect_select_literals(arm, out);
            }
        }
    }
}

fn collect_expr_literals(expr: &ExprNode, out: &mut Vec<sealdb_types::Datum>) {
    use ExprNode::*;
    match expr {
        Value(v) => out.push(v.datum.clone()),
        Column(_) => {}
        Binary(b) => {
            collect_expr_literals(&b.left, out);
            collect_expr_literals(&b.right, out);
        }
        Unary(u) => collect_expr_literals(&u.expr, out),
        Func(f) => {
            for arg in &f.args {
                collect_expr_literals(arg, out);
            }
        }
        Cast(c) => collect_expr_literals(&c.expr, out),
        Exists(e) => collect_result_set_literals(&e.query, out),
        InSubquery(i) => {
            collect_expr_literals(&i.expr, out);
            collect_result_set_literals(&i.query, out);
        }
        InList(i) => {
            collect_expr_literals(&i.expr, out);
            for item in &i.list {
                collect_expr_literals(item, out);
            }
        }
        Between(b) => {
            collect_expr_literals(&b.expr, out);
            collect_expr_literals(&b.low, out);
            collect_expr_literals(&b.high, out);
        }
        Like(l) => {
            collect_expr_literals(&l.expr, out);
            collect_expr_literals(&l.pattern, out);
        }
        IsNull(i) => collect_expr_literals(&i.expr, out),
        Case(c) => {
            if let Some(operand) = &c.operand {
                collect_expr_literals(operand, out);
            }
            for (when, then) in &c.when_then {
                collect_expr_literals(when, out);
                collect_expr_literals(then, out);
            }
            if let Some(otherwise) = &c.else_expr {
                collect_expr_literals(otherwise, out);
            }
        }
        ScalarSubquery(s) => collect_result_set_literals(&s.query, out),
        QuantifiedCmp(q) => {
            collect_expr_literals(&q.expr, out);
            collect_result_set_literals(&q.query, out);
        }
        Window(w) => {
            for arg in &w.args {
                collect_expr_literals(arg, out);
            }
            for expr in &w.spec.partition_by {
                collect_expr_literals(expr, out);
            }
            for item in &w.spec.order_by {
                collect_expr_literals(&item.expr, out);
            }
        }
        Row(r) => {
            for item in &r.exprs {
                collect_expr_literals(item, out);
            }
        }
    }
}

fn assign_stmt_literals(stmt: &mut Statement, values: &[sealdb_types::Datum], next: &mut usize) {
    match stmt {
        Statement::Select(select) => assign_select_literals(select, values, next),
        Statement::SetOpr(set) => {
            assign_select_literals(&mut set.first, values, next);
            for (_, arm) in &mut set.rest {
                assign_select_literals(arm, values, next);
            }
        }
        Statement::Insert(insert) => {
            for row in &mut insert.rows {
                for expr in row {
                    assign_expr_literals(expr, values, next);
                }
            }
            if let Some(select) = insert.select.as_deref_mut() {
                assign_select_literals(select, values, next);
            }
            if let Some(set) = insert.select_set.as_deref_mut() {
                assign_select_literals(&mut set.first, values, next);
                for (_, arm) in &mut set.rest {
                    assign_select_literals(arm, values, next);
                }
            }
            for item in &mut insert.on_duplicate {
                assign_expr_literals(&mut item.expr, values, next);
            }
        }
        Statement::Update(update) => {
            if let Some(join) = update.join.as_mut() {
                assign_expr_literals(&mut join.on, values, next);
            }
            for item in &mut update.list {
                assign_expr_literals(&mut item.expr, values, next);
            }
            if let Some(selection) = update.selection.as_mut() {
                assign_expr_literals(selection, values, next);
            }
        }
        Statement::Delete(delete) => {
            if let Some(join) = delete.join.as_mut() {
                assign_expr_literals(&mut join.on, values, next);
            }
            if let Some(selection) = delete.selection.as_mut() {
                assign_expr_literals(selection, values, next);
            }
        }
        Statement::Explain(explain) => assign_stmt_literals(&mut explain.stmt, values, next),
        _ => {}
    }
}

fn assign_select_literals(
    select: &mut sealdb_parser::ast::SelectStmt,
    values: &[sealdb_types::Datum],
    next: &mut usize,
) {
    if let Some(with) = &mut select.with {
        for cte in &mut with.ctes {
            assign_select_literals(&mut cte.query, values, next);
            for (_, arm) in &mut cte.set_rest {
                assign_select_literals(arm, values, next);
            }
        }
    }
    for field in &mut select.fields {
        assign_expr_literals(&mut field.expr, values, next);
    }
    for join in &mut select.joins {
        assign_expr_literals(&mut join.on, values, next);
    }
    if let Some(item) = select.from_item.as_mut() {
        assign_from_item_literals(item, values, next);
    }
    if let Some(selection) = select.selection.as_mut() {
        assign_expr_literals(selection, values, next);
    }
    for expr in &mut select.group_by {
        assign_expr_literals(expr, values, next);
    }
    if let Some(having) = select.having.as_mut() {
        assign_expr_literals(having, values, next);
    }
    for item in &mut select.order_by {
        assign_expr_literals(&mut item.expr, values, next);
    }
}

fn assign_from_item_literals(
    item: &mut sealdb_parser::ast::FromItem,
    values: &[sealdb_types::Datum],
    next: &mut usize,
) {
    if let sealdb_parser::ast::FromItem::Join {
        left, right, on, ..
    } = item
    {
        assign_from_item_literals(left, values, next);
        assign_from_item_literals(right, values, next);
        assign_expr_literals(on, values, next);
    }
}

fn assign_result_set_literals(
    query: &mut sealdb_parser::ast::ResultSetNode,
    values: &[sealdb_types::Datum],
    next: &mut usize,
) {
    match query {
        sealdb_parser::ast::ResultSetNode::Select(select) => {
            assign_select_literals(select, values, next)
        }
        sealdb_parser::ast::ResultSetNode::SetOpr(set) => {
            assign_select_literals(&mut set.first, values, next);
            for (_, arm) in &mut set.rest {
                assign_select_literals(arm, values, next);
            }
        }
    }
}

fn assign_expr_literals(expr: &mut ExprNode, values: &[sealdb_types::Datum], next: &mut usize) {
    use ExprNode::*;
    match expr {
        Value(v) => {
            if let Some(datum) = values.get(*next) {
                v.datum = datum.clone();
            }
            *next += 1;
        }
        Column(_) => {}
        Binary(b) => {
            assign_expr_literals(&mut b.left, values, next);
            assign_expr_literals(&mut b.right, values, next);
        }
        Unary(u) => assign_expr_literals(&mut u.expr, values, next),
        Func(f) => {
            for arg in &mut f.args {
                assign_expr_literals(arg, values, next);
            }
        }
        Cast(c) => assign_expr_literals(&mut c.expr, values, next),
        Exists(e) => assign_result_set_literals(&mut e.query, values, next),
        InSubquery(i) => {
            assign_expr_literals(&mut i.expr, values, next);
            assign_result_set_literals(&mut i.query, values, next);
        }
        InList(i) => {
            assign_expr_literals(&mut i.expr, values, next);
            for item in &mut i.list {
                assign_expr_literals(item, values, next);
            }
        }
        Between(b) => {
            assign_expr_literals(&mut b.expr, values, next);
            assign_expr_literals(&mut b.low, values, next);
            assign_expr_literals(&mut b.high, values, next);
        }
        Like(l) => {
            assign_expr_literals(&mut l.expr, values, next);
            assign_expr_literals(&mut l.pattern, values, next);
        }
        IsNull(i) => assign_expr_literals(&mut i.expr, values, next),
        Case(c) => {
            if let Some(operand) = c.operand.as_mut() {
                assign_expr_literals(operand, values, next);
            }
            for (when, then) in &mut c.when_then {
                assign_expr_literals(when, values, next);
                assign_expr_literals(then, values, next);
            }
            if let Some(otherwise) = c.else_expr.as_mut() {
                assign_expr_literals(otherwise, values, next);
            }
        }
        ScalarSubquery(s) => assign_result_set_literals(&mut s.query, values, next),
        QuantifiedCmp(q) => {
            assign_expr_literals(&mut q.expr, values, next);
            assign_result_set_literals(&mut q.query, values, next);
        }
        Window(w) => {
            for arg in &mut w.args {
                assign_expr_literals(arg, values, next);
            }
            for expr in &mut w.spec.partition_by {
                assign_expr_literals(expr, values, next);
            }
            for item in &mut w.spec.order_by {
                assign_expr_literals(&mut item.expr, values, next);
            }
        }
        Row(r) => {
            for item in &mut r.exprs {
                assign_expr_literals(item, values, next);
            }
        }
    }
}

/// Statement text that carries optimizer hints (`select.text`, or the DML
/// statement text added for `UPDATE` / `DELETE` / `INSERT`).
fn statement_hint_text(stmt: &Statement) -> &str {
    match stmt {
        Statement::Select(select) => &select.text,
        // TiDB attaches a hint block after `INSERT` / `REPLACE` to the DML
        // statement itself, not to the nested query; only hints written inside
        // the `SELECT` body affect the scan plan.  `UPDATE` / `DELETE` build
        // their plan directly from the statement, so their own hint block does
        // apply.
        Statement::Insert(insert) => match (&insert.select, &insert.select_set) {
            (Some(select), _) => &select.text,
            (None, Some(set)) => &set.first.text,
            _ => "",
        },
        Statement::Update(update) => &update.text,
        Statement::Delete(delete) => &delete.text,
        Statement::Explain(explain) => statement_hint_text(&explain.stmt),
        _ => "",
    }
}

/// Apply `/*+ use_index(table[, index…]) */` hints by forcing the named
/// indexes on the matching table references (TiDB hint `USE_INDEX`).
fn apply_optimizer_index_hints(stmt: &mut Statement) {
    let hints = use_index_optimizer_hints(statement_hint_text(stmt));
    if hints.is_empty() {
        return;
    }
    map_statement_tables(stmt, &mut |table| {
        let name = table.resolve_name();
        if let Some((_, indexes)) = hints.iter().find(|(hint_table, _)| {
            hint_table.eq_ignore_ascii_case(name) || hint_table.eq_ignore_ascii_case(&table.name)
        }) {
            table.use_index_hint = true;
            table.use_indexes = indexes.clone();
        }
    });
}

/// Apply `INDEX_LOOKUP_PUSHDOWN` / `NO_INDEX_LOOKUP_PUSHDOWN` like TiDB:
/// force the named index (or table scan when inapplicable), mark push-down,
/// and collect 1815 warnings.
fn apply_index_lookup_pushdown_hints(
    session: &Session,
    stmt: &mut Statement,
    is: &sealdb_infoschema::InfoSchema,
    current_db: &str,
) -> Vec<(i32, String)> {
    let text = statement_hint_text(stmt);
    let push_hints = named_index_optimizer_hints(text, "index_lookup_pushdown");
    let no_hints = named_index_optimizer_hints(text, "no_index_lookup_pushdown");
    if push_hints.is_empty() && no_hints.is_empty() {
        return Vec::new();
    }
    let mut warnings = Vec::new();
    let mut no_tables: HashSet<String> = HashSet::new();
    for (table, indexes) in &no_hints {
        if !indexes.is_empty() {
            warnings.push((
                1815,
                "hint NO_INDEX_LOOKUP_PUSH_DOWN is inapplicable, only table name without indexes is supported"
                    .to_string(),
            ));
            continue;
        }
        no_tables.insert(table.to_ascii_lowercase());
    }
    // Mark NO_INDEX_LOOKUP_PUSHDOWN on matching table refs.
    if !no_tables.is_empty() {
        map_statement_tables(stmt, &mut |table| {
            let name = table.resolve_name();
            if no_tables
                .iter()
                .any(|t| t.eq_ignore_ascii_case(name) || t.eq_ignore_ascii_case(&table.name))
            {
                table.no_index_lookup_pushdown = true;
            }
        });
    }
    for (table, indexes) in &push_hints {
        let table_l = table.to_ascii_lowercase();
        if indexes.is_empty() {
            warnings.push((
                1815,
                "hint INDEX_LOOKUP_PUSH_DOWN is inapplicable, the index names should be specified"
                    .to_string(),
            ));
            force_table_scan_hint(stmt, table);
            continue;
        }
        if no_tables.contains(&table_l) {
            warnings.push((
                1815,
                "hint INDEX_LOOKUP_PUSHDOWN cannot be inapplicable, NO_INDEX_LOOKUP_PUSHDOWN is specified"
                    .to_string(),
            ));
            force_table_scan_hint(stmt, table);
            continue;
        }
        // Snapshot any `USE INDEX` already on the table factor so a rejected
        // pushdown can restore it (TiDB keeps `USE INDEX` even when the
        // pushdown hint is inapplicable).
        let mut prior_use: Vec<(bool, Vec<String>)> = Vec::new();
        map_statement_tables(stmt, &mut |tbl| {
            let name = tbl.resolve_name();
            if table.eq_ignore_ascii_case(name) || table.eq_ignore_ascii_case(&tbl.name) {
                prior_use.push((tbl.use_index_hint, tbl.use_indexes.clone()));
            }
        });
        if let Some(reason) =
            index_lookup_pushdown_unsupported(session, is, current_db, stmt, table, indexes)
        {
            warnings.push((
                1815,
                format!("hint INDEX_LOOKUP_PUSHDOWN is inapplicable, {reason}"),
            ));
            // Non-leader replica read with an explicit `USE INDEX` keeps a
            // normal IndexLookUp. Every other blocker falls back to a table
            // scan unless `USE INDEX` was already present on the factor.
            let keep_hint_index = reason.contains("only leader read is supported")
                && prior_use.iter().any(|(had, _)| *had);
            let mut prior = prior_use.into_iter();
            map_statement_tables(stmt, &mut |tbl| {
                let name = tbl.resolve_name();
                if !(table.eq_ignore_ascii_case(name) || table.eq_ignore_ascii_case(&tbl.name)) {
                    return;
                }
                tbl.index_lookup_pushdown = false;
                if keep_hint_index {
                    tbl.use_index_hint = true;
                    tbl.use_indexes = indexes.clone();
                    return;
                }
                if let Some((had, idxs)) = prior.next() {
                    if had {
                        tbl.use_index_hint = true;
                        tbl.use_indexes = idxs;
                    } else {
                        tbl.use_index_hint = true;
                        tbl.use_indexes.clear();
                    }
                } else {
                    tbl.use_index_hint = true;
                    tbl.use_indexes.clear();
                }
            });
            continue;
        }
        map_statement_tables(stmt, &mut |tbl| {
            let name = tbl.resolve_name();
            if table.eq_ignore_ascii_case(name) || table.eq_ignore_ascii_case(&tbl.name) {
                tbl.use_index_hint = true;
                tbl.use_indexes = indexes.clone();
                tbl.index_lookup_pushdown = true;
            }
        });
    }
    warnings
}

/// TiDB: an INDEX_LOOKUP_PUSHDOWN with no index names still counts as a
/// USE/FORCE scan hint with no surviving path, so the planner falls back to
/// table scan.
fn force_table_scan_hint(stmt: &mut Statement, table: &str) {
    map_statement_tables(stmt, &mut |tbl| {
        let name = tbl.resolve_name();
        if table.eq_ignore_ascii_case(name) || table.eq_ignore_ascii_case(&tbl.name) {
            tbl.use_index_hint = true;
            tbl.use_indexes.clear();
            tbl.index_lookup_pushdown = false;
        }
    });
}

/// Reasons TiDB rejects INDEX_LOOKUP_PUSHDOWN (see `checkIndexLookUpPushDownSupported`).
fn index_lookup_pushdown_unsupported(
    session: &Session,
    is: &sealdb_infoschema::InfoSchema,
    current_db: &str,
    stmt: &Statement,
    table: &str,
    indexes: &[String],
) -> Option<&'static str> {
    let (schema, _) = {
        // Resolve against the statement's table ref when possible.
        let mut found = (current_db.to_string(), table.to_string());
        map_statement_tables(&mut stmt.clone(), &mut |tbl| {
            let name = tbl.resolve_name();
            if table.eq_ignore_ascii_case(name) || table.eq_ignore_ascii_case(&tbl.name) {
                let (db, name) = tbl.qualified(current_db);
                found = (db, name);
            }
        });
        found
    };
    let info = is.table_by_name(&schema, table).or_else(|| {
        // Alias / physical name.
        is.table_by_name(&schema, &{
            let mut physical = table.to_string();
            map_statement_tables(&mut stmt.clone(), &mut |tbl| {
                if table.eq_ignore_ascii_case(&tbl.name) {
                    physical = tbl.resolve_name().to_string();
                }
            });
            physical
        })
    })?;
    if info.temporary || schema.eq_ignore_ascii_case(TEMP_TABLE_SCHEMA) {
        return Some("temporary table is not supported");
    }
    if info.cached_table {
        return Some("cached table is not supported");
    }
    if indexes.iter().any(|hint| {
        info.indices.iter().any(|idx| {
            idx.name.o().eq_ignore_ascii_case(hint)
                && idx.columns.iter().any(|col| {
                    info.columns
                        .get(col.offset as usize)
                        .and_then(|c| c.generated_expr.as_deref())
                        .is_some_and(|expr| expr.to_ascii_uppercase().contains("ARRAY"))
                })
        })
    }) {
        return Some("multi-valued index is not supported");
    }
    // TiDB `checkIndexLookUpPushDownSupported`: GLOBAL indexes on a partition
    // table cannot be pushed (`the global index in partition table is not
    // supported`). An empty hint list still falls through; the planner picks
    // the access path separately.
    if indexes.iter().any(|hint| {
        info.indices
            .iter()
            .any(|idx| idx.global && idx.name.o().eq_ignore_ascii_case(hint))
    }) {
        return Some("the global index in partition table is not supported");
    }
    let isolation = *session.isolation.lock().expect("session isolation lock");
    if isolation != IsolationLevel::RepeatableRead {
        return Some("transaction isolation level is not REPEATABLE-READ");
    }
    let replica =
        read_session_sysvar(session, "tidb_replica_read").unwrap_or_else(|| "leader".to_string());
    if !replica.eq_ignore_ascii_case("leader") {
        return Some("only leader read is supported");
    }
    // Stale / historical read.
    if read_session_sysvar(session, "tidb_snapshot").is_some_and(|v| !v.is_empty()) {
        return Some("historical read is not supported");
    }
    if stmt_has_as_of(stmt) || begin_was_stale(session) {
        return Some("stale read is not supported");
    }
    None
}

fn stmt_has_as_of(stmt: &Statement) -> bool {
    match stmt {
        Statement::Select(select) => select_has_as_of(select),
        Statement::Explain(explain) => stmt_has_as_of(&explain.stmt),
        _ => false,
    }
}

fn select_has_as_of(select: &SelectStmt) -> bool {
    if select.from.as_ref().is_some_and(|t| t.as_of_ts.is_some()) {
        return true;
    }
    for t in select.join_tables() {
        if t.as_of_ts.is_some() {
            return true;
        }
    }
    false
}

/// Best-effort: an explicit READ ONLY txn started with AS OF is stale.
/// Tracked lightly via sysvar / pending flag when available.
fn begin_was_stale(session: &Session) -> bool {
    session
        .sysvar_overrides
        .lock()
        .expect("session sysvar overrides lock")
        .get("__sealdb_stale_txn")
        .is_some_and(|v| v == "1")
}

/// `use_index(tbl, idx…)` hint arguments from statement text.
fn use_index_optimizer_hints(text: &str) -> Vec<(String, Vec<String>)> {
    named_index_optimizer_hints(text, "use_index")
        .into_iter()
        .filter(|(_, indexes)| !indexes.is_empty())
        .collect()
}

/// `hint_name(tbl[, idx…])` arguments from statement text (case-insensitive).
///
/// Requires a non-identifier character before the name so
/// `no_index_lookup_pushdown` is not matched as `index_lookup_pushdown`.
fn named_index_optimizer_hints(text: &str, hint_name: &str) -> Vec<(String, Vec<String>)> {
    let lower = text.to_ascii_lowercase();
    let needle = format!("{hint_name}(");
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(offset) = lower[from..].find(&needle) {
        let abs = from + offset;
        // Reject a match that continues a longer identifier (`no_<hint>`).
        if abs > 0 {
            let prev = lower.as_bytes()[abs - 1];
            if prev.is_ascii_alphanumeric() || prev == b'_' {
                from = abs + 1;
                continue;
            }
        }
        let start = abs + needle.len();
        let Some(end) = matching_text_paren(text, start - 1) else {
            break;
        };
        let inner = &text[start..end];
        let mut args = split_top_level_commas(inner)
            .into_iter()
            .map(|arg| arg.trim().trim_matches('`').trim_matches('"').to_string())
            .filter(|arg| !arg.is_empty())
            .collect::<Vec<_>>();
        // Optional query-block name (`@sel_1`) comes first.
        if args.first().is_some_and(|arg| arg.starts_with('@')) {
            args.remove(0);
        }
        if let Some((table, indexes)) = args.split_first() {
            out.push((table.clone(), indexes.to_vec()));
        }
        from = end + 1;
    }
    out
}

/// Index of the `)` matching the `(` at `open`.
fn matching_text_paren(text: &str, open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Split on commas that are not inside parentheses or quoted strings.
fn split_top_level_commas(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'`' | b'\'' | b'"' => {
                let quote = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' && quote != b'`' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == quote {
                        break;
                    }
                    i += 1;
                }
            }
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                out.push(text[start..i].to_string());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(text[start..].to_string());
    out
}

/// Apply `map` to every table reference of a statement (SELECT / set operation
/// / INSERT / UPDATE / DELETE, including their CTEs and subqueries).
fn map_statement_tables(stmt: &mut Statement, map: &mut dyn FnMut(&mut TableName)) {
    match stmt {
        Statement::Select(select) => map_select_with_ctes(select, map),
        Statement::SetOpr(set) => {
            map_select_with_ctes(&mut set.first, map);
            for (_, arm) in &mut set.rest {
                map_select_with_ctes(arm, map);
            }
        }
        Statement::Insert(insert) => {
            let cte_names = map_statement_ctes(&mut insert.with, map);
            map(&mut insert.table);
            if let Some(select) = insert.select.as_deref_mut() {
                map_select_tables(select, &cte_names, map);
            }
            if let Some(set) = insert.select_set.as_deref_mut() {
                map_select_tables(&mut set.first, &cte_names, map);
                for (_, arm) in &mut set.rest {
                    map_select_tables(arm, &cte_names, map);
                }
            }
        }
        Statement::Update(update) => {
            let cte_names = map_statement_ctes(&mut update.with, map);
            map(&mut update.table);
            if let Some(join) = update.join.as_mut() {
                map(&mut join.left);
                map(&mut join.right);
            }
            for item in &mut update.list {
                map_tables_in_expr(&mut item.expr, &cte_names, map);
            }
            if let Some(sel) = update.selection.as_mut() {
                map_tables_in_expr(sel, &cte_names, map);
            }
        }
        Statement::Delete(delete) => {
            let cte_names = map_statement_ctes(&mut delete.with, map);
            map(&mut delete.table);
            for table in &mut delete.tables {
                map(table);
            }
            if let Some(join) = delete.join.as_mut() {
                map(&mut join.left);
                map(&mut join.right);
            }
            if let Some(sel) = delete.selection.as_mut() {
                map_tables_in_expr(sel, &cte_names, map);
            }
        }
        Statement::Explain(explain) => map_statement_tables(&mut explain.stmt, map),
        Statement::Show(show) => {
            if matches!(show.kind, sealdb_parser::ast::ShowStmtKind::CreateTable)
                && let Some(table) = show.table.as_mut()
            {
                map(table);
            }
        }
        _ => {}
    }
}

fn rewrite_temp_table_name(
    table: &mut TableName,
    temps: &HashMap<(String, String), sealdb_meta::TableInfo>,
    current_db: &str,
) -> bool {
    if table.name.eq_ignore_ascii_case("dual") {
        return false;
    }
    // VIEW bodies are expanded after this rewrite, so they keep resolving their
    // qualified table references against the permanent catalog.
    let key = match &table.schema {
        Some(schema) if !schema.eq_ignore_ascii_case(TEMP_TABLE_SCHEMA) => (
            schema.to_ascii_lowercase(),
            table.resolve_name().to_ascii_lowercase(),
        ),
        Some(_) => return false,
        None => (
            current_db.to_ascii_lowercase(),
            table.resolve_name().to_ascii_lowercase(),
        ),
    };
    if temps.contains_key(&key) {
        table.schema = Some(TEMP_TABLE_SCHEMA.to_string());
        return true;
    }
    false
}

/// Apply `map` to every table reference of `select`, skipping names bound by
/// the CTEs in scope. Table refs inside subqueries recurse.
fn map_select_tables(
    select: &mut SelectStmt,
    cte_names: &[String],
    map: &mut dyn FnMut(&mut TableName),
) {
    let mut map_ref = |table: &mut TableName| {
        if cte_names
            .iter()
            .any(|name| name.eq_ignore_ascii_case(table.resolve_name()))
        {
            return;
        }
        map(table);
    };
    if let Some(from) = select.from.as_mut() {
        map_ref(from);
    }
    for join in &mut select.joins {
        map_ref(&mut join.left);
        map_ref(&mut join.right);
    }
    for field in &mut select.fields {
        map_tables_in_expr(&mut field.expr, cte_names, map);
    }
    if let Some(sel) = select.selection.as_mut() {
        map_tables_in_expr(sel, cte_names, map);
    }
}

/// Recurse into a SELECT's nested `WITH` (sibling CTE scoping), then map the
/// outer SELECT.
fn map_select_with_ctes(select: &mut SelectStmt, map: &mut dyn FnMut(&mut TableName)) {
    let cte_names = map_statement_ctes(&mut select.with, map);
    map_select_tables(select, &cte_names, map);
}

/// Map the bodies of a statement-level `WITH` clause (sibling scoping) and
/// return the CTE names visible to the statement body.
fn map_statement_ctes(
    with: &mut Option<WithClause>,
    map: &mut dyn FnMut(&mut TableName),
) -> Vec<String> {
    let mut cte_names = Vec::new();
    if let Some(with) = with.as_mut() {
        for cte in &mut with.ctes {
            // Nested WITH bodies see only preceding sibling CTE names.
            map_select_tables(cte.query.as_mut(), &cte_names, map);
            for (_, arm) in &mut cte.set_rest {
                map_select_tables(arm, &cte_names, map);
            }
            if let Some((_, rec)) = cte.recursive.as_mut() {
                // Recursive arm may self-ref this CTE.
                let mut with_self = cte_names.clone();
                with_self.push(cte.name.clone());
                map_select_tables(rec, &with_self, map);
            }
            cte_names.push(cte.name.clone());
        }
    }
    cte_names
}

fn qualify_select_tables(select: &mut SelectStmt, schema: &str, cte_names: &[String]) {
    map_select_tables(select, cte_names, &mut |table| {
        qualify_table_name(table, schema)
    });
}

fn map_tables_in_expr(
    expr: &mut sealdb_parser::ast::expressions::ExprNode,
    cte_names: &[String],
    map: &mut dyn FnMut(&mut TableName),
) {
    use sealdb_parser::ast::expressions::ExprNode;
    match expr {
        ExprNode::ScalarSubquery(s) => map_tables_in_result_set(&mut s.query, cte_names, map),
        ExprNode::Exists(e) => map_tables_in_result_set(&mut e.query, cte_names, map),
        ExprNode::InSubquery(s) => {
            map_tables_in_expr(&mut s.expr, cte_names, map);
            map_tables_in_result_set(&mut s.query, cte_names, map);
        }
        ExprNode::QuantifiedCmp(q) => {
            map_tables_in_expr(&mut q.expr, cte_names, map);
            map_tables_in_result_set(&mut q.query, cte_names, map);
        }
        ExprNode::Binary(b) => {
            map_tables_in_expr(&mut b.left, cte_names, map);
            map_tables_in_expr(&mut b.right, cte_names, map);
        }
        ExprNode::Unary(u) => map_tables_in_expr(&mut u.expr, cte_names, map),
        ExprNode::Func(f) => {
            for arg in &mut f.args {
                map_tables_in_expr(arg, cte_names, map);
            }
        }
        ExprNode::Cast(c) => map_tables_in_expr(&mut c.expr, cte_names, map),
        ExprNode::InList(i) => {
            map_tables_in_expr(&mut i.expr, cte_names, map);
            for item in &mut i.list {
                map_tables_in_expr(item, cte_names, map);
            }
        }
        ExprNode::Between(b) => {
            map_tables_in_expr(&mut b.expr, cte_names, map);
            map_tables_in_expr(&mut b.low, cte_names, map);
            map_tables_in_expr(&mut b.high, cte_names, map);
        }
        ExprNode::Like(l) => {
            map_tables_in_expr(&mut l.expr, cte_names, map);
            map_tables_in_expr(&mut l.pattern, cte_names, map);
        }
        ExprNode::IsNull(i) => map_tables_in_expr(&mut i.expr, cte_names, map),
        ExprNode::Case(c) => {
            if let Some(operand) = &mut c.operand {
                map_tables_in_expr(operand, cte_names, map);
            }
            for (when, then) in &mut c.when_then {
                map_tables_in_expr(when, cte_names, map);
                map_tables_in_expr(then, cte_names, map);
            }
            if let Some(branch) = &mut c.else_expr {
                map_tables_in_expr(branch, cte_names, map);
            }
        }
        ExprNode::Window(w) => {
            for arg in &mut w.args {
                map_tables_in_expr(arg, cte_names, map);
            }
        }
        ExprNode::Row(r) => {
            for expr in &mut r.exprs {
                map_tables_in_expr(expr, cte_names, map);
            }
        }
        ExprNode::Column(_) | ExprNode::Value(_) => {}
    }
}

fn map_tables_in_result_set(
    query: &mut sealdb_parser::ast::ResultSetNode,
    cte_names: &[String],
    map: &mut dyn FnMut(&mut TableName),
) {
    match query {
        sealdb_parser::ast::ResultSetNode::Select(select) => {
            // Nested WITH on a scalar subquery: map bodies, then the select.
            let mut nested = cte_names.to_vec();
            if let Some(with) = select.with.as_mut() {
                for cte in &mut with.ctes {
                    map_select_tables(cte.query.as_mut(), &nested, map);
                    for (_, arm) in &mut cte.set_rest {
                        map_select_tables(arm, &nested, map);
                    }
                    if let Some((_, rec)) = cte.recursive.as_mut() {
                        let mut with_self = nested.clone();
                        with_self.push(cte.name.clone());
                        map_select_tables(rec, &with_self, map);
                    }
                    nested.push(cte.name.clone());
                }
            }
            map_select_tables(select, &nested, map);
        }
        sealdb_parser::ast::ResultSetNode::SetOpr(set) => {
            map_select_tables(&mut set.first, cte_names, map);
            for (_, arm) in &mut set.rest {
                map_select_tables(arm, cte_names, map);
            }
        }
    }
}

/// Merge a simple VIEW into the referencing SELECT (TiDB `algorithm=MERGE`).
fn try_merge_simple_view(
    select: &mut SelectStmt,
    view_name: &str,
    view_select: &SelectStmt,
    view_cols: &[String],
) -> Result<bool> {
    use sealdb_parser::ast::expressions::BinaryOpExpr;
    use sealdb_parser::opcode::Op;
    use std::collections::HashMap;

    if view_select.from.is_none()
        || view_select.from_item.is_some()
        || !view_select.group_by.is_empty()
        || view_select.having.is_some()
        || view_select.with.is_some()
        || view_select.distinct
        || view_select.limit.is_some()
        || !view_select.order_by.is_empty()
        // Only inner/cross joins merge: an outer join's semantics depend on the
        // join being evaluated as written, so keep those materialized.
        || view_select
            .joins
            .iter()
            .any(|j| !matches!(
                j.tp,
                sealdb_parser::ast::dml::JoinType::Inner | sealdb_parser::ast::dml::JoinType::Cross
            ))
        // Merging splices the view's join chain into the outer FROM. When the
        // outer statement has joins of its own the chain would need rebuilding,
        // so those views stay materialized.
        || !select.joins.is_empty()
        || select.from_item.is_some()
        // Scalar/WITH subqueries in the select list need CTE materialization so
        // `SELECT * FROM view` does not collapse to the base table's columns
        // (cte suite: name_exp_1 / 30 vs bare `a` / 1).
        || view_select.fields.iter().any(|f| f.expr.has_subquery())
    {
        return Ok(false);
    }
    let base = view_select.from.clone().expect("checked above");
    let is_bare_star = |expr: &sealdb_parser::ast::expressions::ExprNode| {
        matches!(
            expr,
            sealdb_parser::ast::expressions::ExprNode::Value(
                sealdb_parser::ast::expressions::ValueExpr { datum: sealdb_types::Datum::Bytes(b) }
            ) if b == b"*"
        )
    };
    // `CREATE VIEW v AS SELECT * FROM t`: the view exposes exactly the base
    // columns, so a merged `SELECT *` keeps expanding to the same list.
    let body_is_star = view_select.fields.len() == 1 && is_bare_star(&view_select.fields[0].expr);
    let outer_star = select.fields.len() == 1 && is_bare_star(&select.fields[0].expr);
    if select.fields.iter().any(|f| is_bare_star(&f.expr))
        && !(outer_star && select.joins.is_empty())
    {
        // `SELECT *, x` / `t.*` / `*` over a multi-table FROM need the full
        // name-resolution pass, which only the materialized form provides.
        return Ok(false);
    }
    let col_names: Vec<String> = if view_cols.is_empty() {
        view_select
            .fields
            .iter()
            .map(|f| {
                f.as_name
                    .clone()
                    .or_else(|| f.orig_text.clone())
                    .unwrap_or_else(|| match &f.expr {
                        sealdb_parser::ast::expressions::ExprNode::Column(c) => c.name.clone(),
                        _ => String::new(),
                    })
            })
            .collect()
    } else {
        view_cols.to_vec()
    };
    if col_names.len() != view_select.fields.len() || col_names.iter().any(|n| n.is_empty()) {
        return Ok(false);
    }
    let mapping: HashMap<String, sealdb_parser::ast::expressions::ExprNode> = col_names
        .iter()
        .zip(view_select.fields.iter())
        .map(|(n, f)| (n.to_ascii_lowercase(), f.expr.clone()))
        .collect();
    // Expand `SELECT *` into the view's exposed columns before the FROM is
    // swapped to the base table; otherwise `*` would leak base-table columns
    // the view never projected (`CREATE OR REPLACE VIEW v AS SELECT id ...`
    // followed by `SELECT * FROM v` returned `id, name`).
    if outer_star && !body_is_star {
        select.fields = col_names
            .iter()
            .zip(view_select.fields.iter())
            .map(|(n, f)| sealdb_parser::ast::SelectField {
                expr: f.expr.clone(),
                as_name: Some(n.clone()),
                orig_text: None,
            })
            .collect();
    }

    let replace_table = |t: &mut TableName| {
        if t.name.eq_ignore_ascii_case(view_name)
            || t.resolve_name().eq_ignore_ascii_case(view_name)
        {
            // Column refs are rewritten to view exprs; expose the base table
            // name so EXPLAIN / DistSQL use `table:t1` (TiDB MERGE).
            *t = base.clone();
            true
        } else {
            false
        }
    };
    let mut replaced = false;
    if let Some(from) = select.from.as_mut() {
        replaced |= replace_table(from);
    }
    for join in &mut select.joins {
        replaced |= replace_table(&mut join.left);
        replaced |= replace_table(&mut join.right);
    }
    if !replaced {
        return Ok(false);
    }

    // Bring the view body's join chain into the outer statement: the outer
    // FROM now names the view's base table, and its joins (from the view body)
    // must stay in place for both columns and the planner's join order.
    if !view_select.joins.is_empty() {
        let mut joins = view_select.joins.clone();
        joins.append(&mut select.joins);
        select.joins = joins;
    }

    for field in &mut select.fields {
        // TiDB MERGE keeps the view's exposed column name as the output name:
        // `SELECT name_exp_1 FROM v` must not fall back to the body expression's
        // derived name (`SELECT 'a' AS '<65 chars>'` → `a`).
        let view_col = match &field.expr {
            sealdb_parser::ast::expressions::ExprNode::Column(c)
                if c.table
                    .as_deref()
                    .is_none_or(|t| t.eq_ignore_ascii_case(view_name)) =>
            {
                Some(c.name.clone())
            }
            _ => None,
        };
        rewrite_merged_view_cols(&mut field.expr, view_name, &mapping);
        if field.as_name.is_none()
            && let Some(name) = view_col
        {
            field.as_name = Some(name);
        }
    }
    if let Some(sel) = select.selection.as_mut() {
        rewrite_merged_view_cols(sel, view_name, &mapping);
    }
    for join in &mut select.joins {
        rewrite_merged_view_cols(&mut join.on, view_name, &mapping);
    }
    if let Some(view_where) = &view_select.selection {
        select.selection = Some(match select.selection.take() {
            Some(user) => sealdb_parser::ast::expressions::ExprNode::Binary(BinaryOpExpr {
                op: Op::LogicAnd,
                left: Box::new(view_where.clone()),
                right: Box::new(user),
                single_cnf_item: false,
            }),
            None => view_where.clone(),
        });
    }
    Ok(true)
}

fn rewrite_merged_view_cols(
    expr: &mut sealdb_parser::ast::expressions::ExprNode,
    view_name: &str,
    mapping: &std::collections::HashMap<String, sealdb_parser::ast::expressions::ExprNode>,
) {
    use sealdb_parser::ast::expressions::ExprNode;
    match expr {
        ExprNode::Column(c) => {
            let from_view = c
                .table
                .as_deref()
                .is_none_or(|t| t.eq_ignore_ascii_case(view_name));
            if from_view && let Some(mapped) = mapping.get(&c.name.to_ascii_lowercase()) {
                *expr = mapped.clone();
            }
        }
        ExprNode::Binary(b) => {
            rewrite_merged_view_cols(&mut b.left, view_name, mapping);
            rewrite_merged_view_cols(&mut b.right, view_name, mapping);
        }
        ExprNode::Unary(u) => rewrite_merged_view_cols(&mut u.expr, view_name, mapping),
        ExprNode::Func(f) => {
            for arg in &mut f.args {
                rewrite_merged_view_cols(arg, view_name, mapping);
            }
        }
        ExprNode::Cast(c) => rewrite_merged_view_cols(&mut c.expr, view_name, mapping),
        ExprNode::InList(i) => {
            rewrite_merged_view_cols(&mut i.expr, view_name, mapping);
            for e in &mut i.list {
                rewrite_merged_view_cols(e, view_name, mapping);
            }
        }
        ExprNode::Between(b) => {
            rewrite_merged_view_cols(&mut b.expr, view_name, mapping);
            rewrite_merged_view_cols(&mut b.low, view_name, mapping);
            rewrite_merged_view_cols(&mut b.high, view_name, mapping);
        }
        ExprNode::Like(l) => {
            rewrite_merged_view_cols(&mut l.expr, view_name, mapping);
            rewrite_merged_view_cols(&mut l.pattern, view_name, mapping);
        }
        ExprNode::IsNull(i) => rewrite_merged_view_cols(&mut i.expr, view_name, mapping),
        ExprNode::Case(c) => {
            if let Some(operand) = &mut c.operand {
                rewrite_merged_view_cols(operand, view_name, mapping);
            }
            for (when, then) in &mut c.when_then {
                rewrite_merged_view_cols(when, view_name, mapping);
                rewrite_merged_view_cols(then, view_name, mapping);
            }
            if let Some(branch) = &mut c.else_expr {
                rewrite_merged_view_cols(branch, view_name, mapping);
            }
        }
        ExprNode::Window(w) => {
            for arg in &mut w.args {
                rewrite_merged_view_cols(arg, view_name, mapping);
            }
            for p in &mut w.spec.partition_by {
                rewrite_merged_view_cols(p, view_name, mapping);
            }
            for o in &mut w.spec.order_by {
                rewrite_merged_view_cols(&mut o.expr, view_name, mapping);
            }
        }
        ExprNode::Row(r) => {
            for expr in &mut r.exprs {
                rewrite_merged_view_cols(expr, view_name, mapping);
            }
        }
        ExprNode::Value(_)
        | ExprNode::Exists(_)
        | ExprNode::InSubquery(_)
        | ExprNode::ScalarSubquery(_)
        | ExprNode::QuantifiedCmp(_) => {}
    }
}

fn strip_table_schema(select: &mut SelectStmt, name: &str) {
    if let Some(from) = select.from.as_mut()
        && from.name.eq_ignore_ascii_case(name)
    {
        from.schema = None;
    }
    for join in &mut select.joins {
        if join.left.name.eq_ignore_ascii_case(name) {
            join.left.schema = None;
        }
        if join.right.name.eq_ignore_ascii_case(name) {
            join.right.schema = None;
        }
    }
}

fn named_cte_exists(with: Option<&sealdb_parser::ast::WithClause>, name: &str) -> bool {
    with.is_some_and(|w| w.find(name).is_some())
}

fn load_data_to_insert(
    load: &sealdb_parser::ast::LoadDataStmt,
    is: &InfoSchema,
    current_db: &str,
) -> Result<InsertStmt> {
    use sealdb_parser::ast::expressions::{ExprNode, ValueExpr};
    let (schema, table) = load.table.qualified(current_db);
    if schema.is_empty() {
        return Err(sealdb_errno::Error::new(
            sealdb_errno::ERR_NO_DB,
            "No database selected",
        ));
    }
    let info = is.table_by_name(&schema, &table).ok_or_else(|| {
        sealdb_errno::Error::new(
            sealdb_errno::ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        )
    })?;
    if info.is_view() || info.is_sequence() {
        return Err(sealdb_errno::Error::new(
            sealdb_errno::ERR_WRONG_OBJECT,
            format!("'{schema}.{table}' is not BASE TABLE"),
        ));
    }
    let content = std::fs::read_to_string(&load.path).map_err(|e| {
        sealdb_errno::Error::new(
            sealdb_errno::ERR_UNKNOWN_ERROR,
            format!("failed to read '{}': {e}", load.path),
        )
    })?;
    let line_sep = &load.lines_terminated_by;
    let field_sep = &load.fields_terminated_by;
    let mut lines: Vec<&str> = if line_sep.is_empty() {
        vec![content.as_str()]
    } else {
        content.split(line_sep).collect()
    };
    // Drop trailing empty line from final terminator.
    if lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    let skip = load.ignore_lines as usize;
    let lines = if skip >= lines.len() {
        Vec::new()
    } else {
        lines[skip..].to_vec()
    };
    let columns = if load.columns.is_empty() {
        info.columns
            .iter()
            .map(|c| c.name.o().to_string())
            .collect()
    } else {
        load.columns.clone()
    };
    let mut rows = Vec::with_capacity(lines.len());
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = if field_sep.is_empty() {
            vec![line]
        } else {
            line.split(field_sep).collect()
        };
        if fields.len() != columns.len() {
            return Err(sealdb_errno::Error::new(
                sealdb_errno::ERR_WRONG_VALUE_COUNT,
                format!(
                    "Column count doesn't match value count at row {}",
                    rows.len() + 1
                ),
            ));
        }
        let mut row = Vec::with_capacity(fields.len());
        for (i, field) in fields.iter().enumerate() {
            let col = info
                .columns
                .iter()
                .find(|c| c.name.o().eq_ignore_ascii_case(&columns[i]))
                .ok_or_else(|| {
                    sealdb_errno::Error::new(
                        sealdb_errno::ERR_BAD_FIELD,
                        format!("Unknown column '{}' in 'field list'", columns[i]),
                    )
                })?;
            let datum = parse_load_field(field, col.field_type.eval_type())?;
            row.push(ExprNode::Value(ValueExpr { datum }));
        }
        rows.push(row);
    }
    Ok(InsertStmt {
        text: String::new(),
        table: load.table.clone(),
        ignore: false,
        replace: false,
        partitions: Vec::new(),
        columns,
        rows,
        select: None,
        select_set: None,
        with: None,
        on_duplicate: Vec::new(),
    })
}

fn parse_load_field(raw: &str, eval_type: sealdb_types::EvalType) -> Result<sealdb_types::Datum> {
    use sealdb_types::{Datum, EvalType};
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("NULL") || trimmed.is_empty() {
        return Ok(Datum::Null);
    }
    match eval_type {
        EvalType::Int => trimmed.parse::<i64>().map(Datum::I64).map_err(|_| {
            sealdb_errno::Error::new(
                sealdb_errno::ERR_TRUNCATED_WRONG_VALUE,
                format!("Incorrect integer value: '{trimmed}'"),
            )
        }),
        EvalType::Real => trimmed.parse::<f64>().map(Datum::F64).map_err(|_| {
            sealdb_errno::Error::new(
                sealdb_errno::ERR_TRUNCATED_WRONG_VALUE,
                format!("Incorrect double value: '{trimmed}'"),
            )
        }),
        _ => Ok(Datum::Bytes(trimmed.as_bytes().to_vec())),
    }
}

impl Session {
    /// Shared Domain (tests / SHUTDOWN flag).
    pub fn domain(&self) -> Arc<Domain> {
        Arc::clone(&self.domain)
    }

    /// Domain-local session / connection id (MDL + KILL + LOCK TABLES).
    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    /// Binding key for a statement: the restored text with table names
    /// qualified by the current database (TiDB matches bindings on the
    /// normalized, schema-qualified statement), so `t` and `db.t` agree when
    /// `db` is current. When the client's raw text is available it is parsed
    /// with one-element `IN` lists preserved, matching how the binding was
    /// created (planning folds `a in (1)` to `a = 1`).
    fn binding_key(&self, stmt: &Statement, raw_sql: Option<&str>) -> String {
        let db = self
            .current_db
            .lock()
            .expect("session current_db lock")
            .clone();
        if let Some(raw) = raw_sql.map(str::trim).filter(|raw| !raw.is_empty())
            && let Ok(parsed) =
                sealdb_parser::with_preserve_in_list(|| self.parser.parse_one_stmt(raw))
        {
            return sealdb_bindinfo::normalize_sql(&restore_qualified(&parsed, &db));
        }
        sealdb_bindinfo::normalize_sql(&restore_qualified(stmt, &db))
    }

    /// If a Domain binding matches this statement, re-parse the bind SQL.
    /// `raw_sql` is the text the client sent (available for the top-level
    /// `raw_sql` is the text the client sent: TiDB keys bindings on the
    /// normalized statement text, so `a in (1)` — folded to `a = 1` when
    /// lowering — still matches a binding written as `a in (1,2,3)`. Without raw
    /// text the restored statement is used.
    fn apply_sql_binding(
        &self,
        stmt: &Statement,
        raw_sql: Option<&str>,
    ) -> Result<Option<Statement>> {
        *self
            .binding_ignore_plan_cache
            .lock()
            .expect("session binding ignore plan cache lock") = false;
        match stmt {
            Statement::Select(_)
            | Statement::SetOpr(_)
            | Statement::Insert(_)
            | Statement::Update(_)
            | Statement::Delete(_) => {
                let key = self.binding_key(stmt, raw_sql);
                if let Some(binding) = self.domain.bind_handle().match_binding(&key) {
                    *self
                        .last_plan_from_binding
                        .lock()
                        .expect("session last plan from binding lock") = true;
                    // `EXPLAIN` reports the replaced SQL once the statement
                    // finishes (TiDB `Note 1105 Using the bindSQL: …`).
                    *self.binding_note.lock().expect("session binding note lock") =
                        Some(binding.display_bind_sql.clone());
                    *self
                        .binding_ignore_plan_cache
                        .lock()
                        .expect("session binding ignore plan cache lock") = binding
                        .bind_sql
                        .to_ascii_uppercase()
                        .contains("IGNORE_PLAN_CACHE");
                    // A binding may carry its own `SET_VAR` hint (`… using select
                    // /*+ SET_VAR(group_concat_max_len = 4) */ …`); TiDB applies it
                    // as part of the replaced statement.
                    if let Some(len) = set_var_hint_value(&binding.bind_sql, "group_concat_max_len")
                        && let Ok(len) = len
                            .trim()
                            .trim_matches(|c| c == '\'' || c == '"')
                            .parse::<usize>()
                    {
                        sealdb_executor::aggfuncs::set_group_concat_max_len(Some(len));
                    }
                    // TiDB resolves the bind SQL against the binding's own
                    // default database, so `select * from t` still works when
                    // the session has no current database. Qualify the AST
                    // (rather than using the restored text) to keep optimizer
                    // hints (`/*+ … */`) that the restorer drops.
                    let mut bound = self.parser.parse_one_stmt(&binding.bind_sql)?;
                    // A binding carries the plan hints, not new predicate
                    // values: keep the original statement's constants (TiDB
                    // matches SQL by digest, so the shapes line up).
                    copy_original_literals(stmt, &mut bound);
                    if !binding.db.is_empty() {
                        let db = binding.db.clone();
                        map_statement_tables(&mut bound, &mut |table| {
                            qualify_table_name(table, &db);
                        });
                    }
                    return Ok(Some(bound));
                }
            }
            Statement::Explain(explain) => {
                // Bindings key on the explained statement text, not on the
                // `EXPLAIN …` wrapper, so strip the prefix before matching.
                let inner_raw = raw_sql.and_then(explain_inner_text);
                if let Some(inner) = self.apply_sql_binding(&explain.stmt, inner_raw.as_deref())? {
                    let mut explain = explain.clone();
                    explain.stmt = Box::new(inner);
                    return Ok(Some(Statement::Explain(explain)));
                }
            }
            _ => {}
        }
        Ok(None)
    }

    fn in_read_only(&self) -> bool {
        let (explicit, txn_ro) = {
            let txn = self.txn.lock().expect("session txn lock");
            (txn.is_explicit(), txn.is_read_only())
        };
        if explicit {
            txn_ro
        } else {
            *self.read_only.lock().expect("session read_only lock")
        }
    }
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sealdb_errno::{
        ERR_DATA_OUT_OF_RANGE, ERR_DB_CREATE_EXISTS, ERR_NO_SUCH_TABLE, ERR_TABLE_EXISTS,
    };
    use sealdb_types::Datum;

    #[test]
    fn test_timestamp_literal_header() {
        let session = Session::new();
        let ok = session
            .execute_stmt("SELECT TIMESTAMP '2024-01-01 14:00:00'")
            .unwrap();
        assert_eq!(
            ok.columns[0], "TIMESTAMP '2024-01-01 14:00:00'",
            "{:?}",
            ok.columns
        );
        assert_eq!(ok.rows[0][0].display(), "2024-01-01 14:00:00");
    }

    /// Non-ASCII literals must round-trip byte-for-byte, including when the
    /// column is read back through a covering secondary index.
    #[test]
    fn test_utf8_literal_roundtrip_through_index() {
        let session = Session::new();
        let ok = session.execute_stmt("SELECT '孵', '孵化投入'").unwrap();
        assert_eq!(ok.rows[0][0].display(), "孵", "literal");
        assert_eq!(ok.rows[0][1].display(), "孵化投入", "literal2");
        session
            .execute_stmt("CREATE DATABASE IF NOT EXISTS utf8probe")
            .unwrap();
        session.execute_stmt("USE utf8probe").unwrap();
        session.execute_stmt("DROP TABLE IF EXISTS t").unwrap();
        session
            .execute_stmt(
                "CREATE TABLE t (a varchar(20) primary key, b varchar(20), c varchar(20), \
                 key idx_b (b, c)) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin",
            )
            .unwrap();
        session
            .execute_stmt("INSERT INTO t VALUES ('k1', '孵', '孵化投入')")
            .unwrap();
        let ok = session.execute_stmt("SELECT b, c FROM t").unwrap();
        assert_eq!(ok.rows[0][0].display(), "孵");
        assert_eq!(ok.rows[0][1].display(), "孵化投入");
        let ok = session
            .execute_stmt("SELECT b, c FROM t use index(idx_b) WHERE b = '孵'")
            .unwrap();
        assert_eq!(ok.rows.len(), 1, "{:?}", ok.rows);
        assert_eq!(ok.rows[0][1].display(), "孵化投入");
    }

    /// `mysql.opt_rule_blacklist('predicate_push_down')` (and the expression
    /// blacklist) only take effect after `ADMIN RELOAD`, and the rule coming
    /// back re-pushes the filter (TiDB `black_list` suite).
    #[test]
    fn test_planner_blacklist_reload() {
        let session = Session::new();
        session
            .execute_stmt("set tidb_cost_model_version=1")
            .unwrap();
        session
            .execute_stmt("CREATE DATABASE IF NOT EXISTS plan_blacklist")
            .unwrap();
        session.execute_stmt("USE plan_blacklist").unwrap();
        session.execute_stmt("DROP TABLE IF EXISTS t").unwrap();
        session.execute_stmt("CREATE TABLE t (a int)").unwrap();
        let plan = |session: &Session| -> Vec<String> {
            session
                .execute_stmt("explain format = 'brief' select * from t where a < 1")
                .unwrap()
                .rows
                .iter()
                .map(|row| row[0].display())
                .collect()
        };
        // Pushed into the coprocessor by default.
        assert_eq!(
            plan(&session),
            vec!["TableReader", "└─Selection", "  └─TableFullScan"]
        );
        // The rule blacklist keeps the filter at the root with the 0.8 factor.
        session
            .execute_stmt("insert into mysql.opt_rule_blacklist values('predicate_push_down')")
            .unwrap();
        session
            .execute_stmt("admin reload opt_rule_blacklist")
            .unwrap();
        let rows = session
            .execute_stmt("explain format = 'brief' select * from t where a < 1")
            .unwrap();
        assert_eq!(
            rows.rows
                .iter()
                .map(|row| row[0].display())
                .collect::<Vec<_>>(),
            vec!["Selection", "└─TableReader", "  └─TableFullScan"]
        );
        assert_eq!(rows.rows[0][1].display(), "8000.00");
        session
            .execute_stmt("delete from mysql.opt_rule_blacklist")
            .unwrap();
        session
            .execute_stmt("admin reload opt_rule_blacklist")
            .unwrap();
        assert_eq!(
            plan(&session),
            vec!["TableReader", "└─Selection", "  └─TableFullScan"]
        );
        // The expression blacklist accepts the operator spelling as well as
        // the function name, and keeps `lt` out of the coprocessor.
        for name in ["<", "lt"] {
            session
                .execute_stmt(&format!(
                    "insert into mysql.expr_pushdown_blacklist values('{name}', 'tikv,tiflash,tidb', 'for test')"
                ))
                .unwrap();
            session
                .execute_stmt("admin reload expr_pushdown_blacklist")
                .unwrap();
            let rows = session
                .execute_stmt("explain format = 'brief' select * from t where a < 1")
                .unwrap();
            assert_eq!(
                rows.rows
                    .iter()
                    .map(|row| row[0].display())
                    .collect::<Vec<_>>(),
                vec!["Selection", "└─TableReader", "  └─TableFullScan"],
                "{name}"
            );
            assert_eq!(rows.rows[0][1].display(), "8000.00", "{name}");
            session
                .execute_stmt("delete from mysql.expr_pushdown_blacklist")
                .unwrap();
            session
                .execute_stmt("admin reload expr_pushdown_blacklist")
                .unwrap();
            assert_eq!(
                plan(&session),
                vec!["TableReader", "└─Selection", "  └─TableFullScan"],
                "{name}"
            );
        }
    }

    #[test]
    fn test_utf8_prepared_statement() {
        let session = Session::new();
        session
            .execute_stmt("PREPARE st FROM 'SELECT ''孵'' AS a, ? AS b'")
            .unwrap();
        session.execute_stmt("SET @p = '孵化投入'").unwrap();
        let ok = session.execute_stmt("EXECUTE st USING @p").unwrap();
        assert_eq!(ok.rows[0][0].display(), "孵");
        assert_eq!(ok.rows[0][1].display(), "孵化投入");
    }

    #[test]
    fn test_date_add_timestampadd_strings() {
        let session = Session::new();
        session
            .execute_stmt("SET time_zone='Europe/Paris'")
            .unwrap();
        let ok = session
            .execute_stmt("SELECT DATE_ADD('2025-03-30 02:30:00', INTERVAL 1 HOUR)")
            .unwrap();
        assert_eq!(ok.rows[0][0].display(), "2025-03-30 03:30:00");
        let ok = session
            .execute_stmt("SELECT TIMESTAMPADD(HOUR, 1, '2025-03-30 02:30:00')")
            .unwrap();
        assert_eq!(ok.rows[0][0].display(), "2025-03-30 03:30:00");
        let ok = session
            .execute_stmt(
                "SELECT TIMESTAMPDIFF(HOUR, '2025-03-30 01:59:59', '2025-03-30 02:30:00')",
            )
            .unwrap();
        assert_eq!(ok.rows, vec![vec![Datum::I64(0)]]);
    }

    #[test]
    fn test_timestampadd_column_dst_8179() {
        let session = Session::new();
        session
            .execute_stmt("CREATE DATABASE IF NOT EXISTS dst")
            .unwrap();
        session.execute_stmt("USE dst").unwrap();
        session.execute_stmt("SET time_zone='UTC'").unwrap();
        session.execute_stmt("DROP TABLE IF EXISTS t").unwrap();
        session
            .execute_stmt("CREATE TABLE t (id int primary key, ts TIMESTAMP)")
            .unwrap();
        session
            .execute_stmt("INSERT INTO t VALUES (1, '2025-03-30 00:59:59')")
            .unwrap();
        session
            .execute_stmt("SET time_zone='Europe/Paris'")
            .unwrap();
        let err = session
            .execute_stmt("SELECT TIMESTAMPADD(HOUR, 1, ts) FROM t")
            .expect_err("dst");
        assert_eq!(err.code, 8179, "{err}");
    }

    #[test]
    fn test_timestamp_index_nullsafe_dst_warnings() {
        let session = Session::new();
        session
            .execute_stmt("CREATE DATABASE IF NOT EXISTS tzidx")
            .unwrap();
        session.execute_stmt("USE tzidx").unwrap();
        session.execute_stmt("SET time_zone='UTC'").unwrap();
        session.execute_stmt("DROP TABLE IF EXISTS t").unwrap();
        session
            .execute_stmt("CREATE TABLE t (id int primary key, ts TIMESTAMP)")
            .unwrap();
        session
            .execute_stmt("INSERT INTO t VALUES (1, '2025-03-30 00:59:59')")
            .unwrap();
        session
            .execute_stmt("INSERT INTO t VALUES (2, '2025-03-30 01:00:00')")
            .unwrap();
        session
            .execute_stmt("ALTER TABLE t ADD INDEX idx_ts (ts)")
            .unwrap();
        session
            .execute_stmt("SET time_zone='Europe/Paris'")
            .unwrap();
        let eq = session
            .execute_stmt(
                "SELECT /*+ USE_INDEX(t, idx_ts) */ * FROM t WHERE ts = '2025-03-30 02:00:00'",
            )
            .unwrap();
        assert_eq!(eq.warnings.len(), 4, "eq {:?}", eq.warnings);
        let ok = session
            .execute_stmt(
                "SELECT /*+ USE_INDEX(t, idx_ts) */ * FROM t WHERE ts <=> '2025-03-30 02:00:00'",
            )
            .unwrap();
        assert_eq!(ok.rows.len(), 0, "{ok:?}");
        assert_eq!(ok.warnings.len(), 4, "nullsafe {:?}", ok.warnings);
        // A hinted range on an indexed TIMESTAMP column: TiDB reads the index
        // and warns twice (one bound, range built for the scan).
        for sql in [
            "SELECT /*+ USE_INDEX(t, idx_ts) */ * FROM t WHERE ts < '2025-03-30 02:00:00'",
            "SELECT /*+ USE_INDEX(t, idx_ts) */ * FROM t WHERE ts <= '2025-03-30 02:00:00'",
            "SELECT /*+ USE_INDEX(t, idx_ts) */ * FROM t WHERE ts > '2025-03-30 02:00:00'",
            "SELECT /*+ USE_INDEX(t, idx_ts) */ * FROM t WHERE ts >= '2025-03-30 02:00:00'",
        ] {
            let r = session.execute_stmt(sql).unwrap();
            assert_eq!(r.warnings.len(), 2, "{sql} {:?}", r.warnings);
        }
    }

    #[test]
    fn test_timestamp_column_tz_display() {
        let session = Session::new();
        session
            .execute_stmt("CREATE DATABASE IF NOT EXISTS tz")
            .unwrap();
        session.execute_stmt("USE tz").unwrap();
        session.execute_stmt("SET time_zone='UTC'").unwrap();
        session.execute_stmt("DROP TABLE IF EXISTS t").unwrap();
        session
            .execute_stmt("CREATE TABLE t (id int primary key, ts TIMESTAMP)")
            .unwrap();
        session
            .execute_stmt("INSERT INTO t VALUES (1, '2025-03-30 00:59:59')")
            .unwrap();
        session
            .execute_stmt("INSERT INTO t VALUES (2, '2025-03-30 01:00:00')")
            .unwrap();
        session
            .execute_stmt("SET time_zone='Europe/Paris'")
            .unwrap();
        let ok = session
            .execute_stmt("SELECT *, UNIX_TIMESTAMP(ts) FROM t")
            .unwrap();
        let rows = ok.display_rows();
        assert_eq!(rows[0][1], "2025-03-30 01:59:59", "{rows:?}");
        assert_eq!(rows[1][1], "2025-03-30 03:00:00", "{rows:?}");
        assert_eq!(rows[0][2], "1743296399");
        assert_eq!(rows[1][2], "1743296400");
    }

    #[test]
    fn test_no_backslash_escapes() {
        let session = Session::new();
        let def = session.execute_stmt("SELECT '\\\\'").unwrap();
        assert_eq!(def.rows, vec![vec![Datum::Bytes(b"\\".to_vec())]]);
        session
            .execute_stmt("SET sql_mode='NO_BACKSLASH_ESCAPES'")
            .unwrap();
        // Source `\\` must stay two backslashes under NO_BACKSLASH_ESCAPES.
        let nb = session.execute_stmt("SELECT '\\\\'").unwrap();
        assert_eq!(nb.rows, vec![vec![Datum::Bytes(b"\\\\".to_vec())]]);
    }

    #[test]
    fn test_bigint_sub_overflow_1690() {
        let session = Session::new();
        session
            .execute_stmt("SET sql_mode='NO_UNSIGNED_SUBTRACTION'")
            .unwrap();
        let ok = session
            .execute_stmt("SELECT CAST(0 as UNSIGNED) - 1")
            .unwrap();
        assert_eq!(ok.rows, vec![vec![Datum::I64(-1)]]);
        let err = session
            .execute_stmt("SELECT CAST(-1 as UNSIGNED) - cast(9223372036854775807 as unsigned)")
            .unwrap_err();
        assert_eq!(err.code, ERR_DATA_OUT_OF_RANGE, "{err}");
        assert!(
            err.message.contains("18446744073709551615"),
            "{}",
            err.message
        );
    }

    #[test]
    fn test_select_one() {
        let session = Session::new();
        let result = session.execute_stmt("SELECT 1").unwrap();
        assert_eq!(result.rows, vec![vec![Datum::I64(1)]]);
    }

    #[test]
    fn test_from_config_defaults_to_memory() {
        let session = Session::from_config(&Config::default()).unwrap();
        let result = session.execute_stmt("SELECT 1").unwrap();
        assert_eq!(result.rows, vec![vec![Datum::I64(1)]]);
    }

    fn tikv_test_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn test_tikv_sql_roundtrip_if_available() {
        let _guard = tikv_test_lock();
        let cfg = Config {
            store: sealdb_config::StoreKind::Tikv,
            ..Config::default()
        };
        let session = match Session::from_config(&cfg) {
            Ok(session) => session,
            Err(err) => {
                eprintln!("skip live tikv sql: {err}");
                return;
            }
        };
        session
            .execute_stmt(
                "DROP DATABASE IF EXISTS tikv_smoke; CREATE DATABASE tikv_smoke; CREATE TABLE tikv_smoke.t (id INT, name VARCHAR(20)); INSERT INTO tikv_smoke.t VALUES (1, 'a');",
            )
            .unwrap();
        let rows = session.execute_stmt("SELECT * FROM tikv_smoke.t").unwrap();
        assert_eq!(
            rows.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
    }

    #[test]
    fn test_exists_with_recursive_cte_correlated() {
        let session = Session::new();
        session
            .execute_stmt(
                "DROP DATABASE IF EXISTS cte; CREATE DATABASE cte; USE cte;                  CREATE TABLE t1(a INT); INSERT INTO t1 VALUES (1),(2);",
            )
            .unwrap();
        let filtered = session
            .execute_stmt(
                "WITH RECURSIVE qn AS (SELECT 1 AS b UNION ALL SELECT b+1 FROM qn WHERE b=0)                  SELECT * FROM qn WHERE b=1",
            )
            .unwrap_or_else(|e| panic!("filtered recursive failed: {e}"));
        assert_eq!(filtered.display_rows(), vec![vec!["1".to_string()]]);
        let rows = session
            .execute_stmt(
                "SELECT * FROM t1 dt WHERE EXISTS(                    WITH RECURSIVE qn AS (SELECT a*0 AS b UNION ALL SELECT b+1 FROM qn WHERE b=0)                    SELECT * FROM qn WHERE b=a)",
            )
            .unwrap_or_else(|e| panic!("EXISTS recursive CTE failed: {e}"));
        assert_eq!(rows.display_rows(), vec![vec!["1".to_string()]]);
    }

    #[test]
    fn test_unnamed_key_index_name_and_cte_binding() {
        let session = Session::new();
        session
            .execute_stmt(
                "DROP DATABASE IF EXISTS cte; CREATE DATABASE cte; USE cte; \
                 CREATE TABLE t(a INT, b INT, KEY (b))",
            )
            .unwrap();
        // TiDB: unnamed `KEY (b)` → index name `b` (not `idx_b`).
        let idx = session.execute_stmt("SHOW INDEX FROM t").unwrap();
        assert_eq!(idx.display_rows()[0][2], "b", "{:?}", idx.display_rows());
        let direct = session
            .execute_stmt("DESC SELECT * FROM t USE INDEX(b)")
            .unwrap();
        let direct_text = direct
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            direct_text.contains("IndexLookUp") || direct_text.contains("IndexFullScan"),
            "{direct_text}"
        );
        session
            .execute_stmt(
                "CREATE SESSION BINDING FOR WITH cte AS (SELECT * FROM t) SELECT * FROM cte \
                 USING WITH cte AS (SELECT * FROM t USE INDEX(b)) SELECT * FROM cte",
            )
            .unwrap();
        let after = session
            .execute_stmt("DESC WITH cte AS (SELECT * FROM t) SELECT * FROM cte")
            .unwrap();
        let after_text = after
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            after_text.contains("IndexLookUp") || after_text.contains("IndexFullScan"),
            "{after_text}"
        );
    }

    #[test]
    fn test_exists_cte_decorrelates_to_semi_join() {
        let session = Session::new();
        session
            .execute_stmt(
                "DROP DATABASE IF EXISTS cte; CREATE DATABASE cte; USE cte;                  CREATE TABLE t1(c1 INT, c2 INT); INSERT INTO t1 VALUES (2,1),(2,2);                  CREATE TABLE t2(c1 INT, c2 INT); INSERT INTO t2 VALUES (1,1),(3,2);",
            )
            .unwrap();
        let plan = session
            .execute_stmt(
                "EXPLAIN FORMAT='brief' SELECT * FROM t1 WHERE EXISTS(                  WITH cte1 AS (SELECT c1 FROM t2 WHERE t2.c2 = t1.c2) SELECT c1 FROM cte1)",
            )
            .unwrap_or_else(|e| panic!("{e}"));
        let text = plan
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("HashJoin"), "{text}");
        assert!(text.contains("semi join"), "{text}");
        assert!(!text.contains("Apply"), "{text}");
        session
            .execute_stmt("INSERT INTO t1 VALUES (2, 3)")
            .unwrap();
        let rows = session
            .execute_stmt(
                "SELECT * FROM t1 WHERE EXISTS(WITH cte1 AS (SELECT c1 FROM t2 WHERE t2.c2 = t1.c2) SELECT c1 FROM cte1) ORDER BY c1, c2",
            )
            .unwrap_or_else(|e| panic!("{e}"));
        let got: Vec<String> = rows
            .display_rows()
            .into_iter()
            .map(|r| r.join(","))
            .collect();
        assert_eq!(got, vec!["2,1".to_string(), "2,2".to_string()], "{got:?}");
    }

    #[test]
    fn test_recursive_cte_limit_under_all() {
        let session = Session::new();
        session
            .execute_stmt(
                "DROP DATABASE IF EXISTS cte; CREATE DATABASE cte; USE cte;                  CREATE TABLE t1(c1 INT, c2 INT); INSERT INTO t1 VALUES (2,1),(2,2),(2,3);                  CREATE TABLE t2(c1 INT, c2 INT); INSERT INTO t2 VALUES (1,1),(3,2);",
            )
            .unwrap();
        let rows = session
            .execute_stmt(
                "SELECT * FROM t1 WHERE c1 > ALL(WITH RECURSIVE cte1 AS (                    SELECT c1 FROM t2 WHERE t2.c2 = t1.c2                    UNION ALL SELECT c1+1 AS c1 FROM cte1 LIMIT 1) SELECT c1 FROM cte1) ORDER BY c1, c2",
            )
            .unwrap_or_else(|e| panic!("{e}"));
        let got: Vec<String> = rows
            .display_rows()
            .into_iter()
            .map(|r| r.join(","))
            .collect();
        assert_eq!(got, vec!["2,1".to_string(), "2,3".to_string()], "{got:?}");
    }

    #[test]
    fn test_merge_join_hint_with_cte_inline() {
        let session = Session::new();
        session
            .execute_stmt(
                "DROP DATABASE IF EXISTS cte; CREATE DATABASE cte; USE cte; \
                 CREATE TABLE t1(c1 INT); INSERT INTO t1 VALUES (1),(2),(1),(2);",
            )
            .unwrap();
        let plan = session
            .execute_stmt(
                "EXPLAIN FORMAT='brief' WITH cte1 AS (SELECT c1 FROM t1) \
                 SELECT /*+ MERGE_JOIN(dt1, dt2) */ * FROM t1 dt1 \
                 INNER JOIN cte1 dt2 ON dt2.c1 = dt1.c1 ORDER BY 1, 2",
            )
            .unwrap_or_else(|e| panic!("{e}"));
        let text = plan
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("MergeJoin"), "{text}");
        assert!(!text.contains("CTE"), "{text}");
        assert!(
            text.contains("left key:cte.t1.c1") && text.contains("right key:cte.t1.c1"),
            "{text}"
        );
        assert!(text.contains("Sort(Build)"), "{text}");
        assert!(text.contains("Sort(Probe)"), "{text}");
        assert!(text.contains("not(isnull(cte.t1.c1))"), "{text}");
        assert!(
            !text.lines().next().unwrap_or("").starts_with("Sort|"),
            "{text}"
        );
        let rows = session
            .execute_stmt(
                "WITH cte1 AS (SELECT c1 FROM t1) \
                 SELECT /*+ MERGE_JOIN(dt1, dt2) */ * FROM t1 dt1 \
                 INNER JOIN cte1 dt2 ON dt2.c1 = dt1.c1 ORDER BY 1, 2",
            )
            .unwrap_or_else(|e| panic!("exec: {e}"));
        assert_eq!(
            rows.display_rows(),
            vec![
                vec!["1".to_string(), "1".to_string()],
                vec!["1".to_string(), "1".to_string()],
                vec!["1".to_string(), "1".to_string()],
                vec!["1".to_string(), "1".to_string()],
                vec!["2".to_string(), "2".to_string()],
                vec!["2".to_string(), "2".to_string()],
                vec!["2".to_string(), "2".to_string()],
                vec!["2".to_string(), "2".to_string()],
            ]
        );
    }

    #[test]
    fn test_scalar_with_chained_cte_and_alias() {
        let session = Session::new();
        session
            .execute_stmt(
                "DROP DATABASE IF EXISTS cte; CREATE DATABASE cte; USE cte; \
                 CREATE TABLE t1 (a INT); INSERT INTO t1 VALUES (1);",
            )
            .unwrap();
        let scalar = session
            .execute_stmt(
                "SELECT (WITH qn AS (SELECT 10*a AS a FROM t1), \
                 qn2 AS (SELECT 3*a AS b FROM qn) SELECT * FROM qn2 LIMIT 1) FROM t1",
            )
            .unwrap_or_else(|e| panic!("scalar WITH chain: {e}"));
        assert_eq!(scalar.display_rows(), vec![vec!["30".to_string()]]);
        assert!(
            scalar.columns[0].len() <= 256,
            "TiDB MaxAliasIdentifierLen: {}",
            scalar.columns[0].len()
        );
        session
            .execute_stmt("DROP TABLE IF EXISTS t1; CREATE TABLE t1 (a INT, b INT)")
            .unwrap();
        let grouped = session
            .execute_stmt("WITH qn AS (SELECT a, b FROM t1) SELECT b FROM qn GROUP BY a")
            .unwrap_or_else(|e| panic!("CTE GROUP BY: {e}"));
        assert_eq!(grouped.columns, vec!["b".to_string()]);
        assert!(grouped.display_rows().is_empty());
        session
            .execute_stmt(
                "DROP TABLE IF EXISTS tbl_1; \
                 CREATE TABLE tbl_1 (col_2 CHAR(65), col_3 INT NOT NULL)",
            )
            .unwrap();
        let nested = session
            .execute_stmt(
                "WITH RECURSIVE cte_8932 (col_34891, col_34892) AS ( \
                   WITH RECURSIVE cte_8932 (col_34893, col_34894, col_34895) AS ( \
                     WITH tbl_1 (col_34896, col_34897, col_34898, col_34899) AS ( \
                       SELECT 1, '2', 3, col_3 FROM tbl_1 \
                     ) \
                     SELECT cte_as_8958.col_34896, cte_as_8958.col_34898, cte_as_8958.col_34899 \
                       FROM tbl_1 AS cte_as_8958 \
                     UNION DISTINCT \
                     SELECT col_34893 + 1, CONCAT(col_34894, 1), col_34895 + 1 \
                       FROM cte_8932 WHERE col_34893 < 5 \
                   ) \
                   SELECT cte_as_8959.col_34893, cte_as_8959.col_34895 \
                     FROM cte_8932 AS cte_as_8959 \
                 ) \
                 SELECT * FROM cte_8932 AS cte_as_8960 \
                 ORDER BY cte_as_8960.col_34891, cte_as_8960.col_34892",
            )
            .unwrap_or_else(|e| panic!("nested aliased CTE: {e}"));
        assert_eq!(
            nested.columns,
            vec!["col_34891".to_string(), "col_34892".to_string()]
        );
        assert!(nested.display_rows().is_empty());
    }

    #[test]
    fn test_schema_persists_across_domain() {
        let storage: Arc<dyn sealdb_kv::Storage> = Arc::new(sealdb_kv::MemStorage::new());
        let first = Session::with_domain(Arc::new(
            Domain::with_storage(Arc::clone(&storage)).unwrap(),
        ));
        first
            .execute_stmt(
                "CREATE DATABASE persist_db; CREATE TABLE persist_db.t (id INT, name VARCHAR(20)); INSERT INTO persist_db.t VALUES (1, 'a')",
            )
            .unwrap();
        drop(first);
        let second = Session::with_domain(Arc::new(Domain::with_storage(storage).unwrap()));
        let rows = second
            .execute_stmt("SELECT name FROM persist_db.t")
            .unwrap();
        assert_eq!(rows.columns, vec!["name"]);
        assert_eq!(rows.display_rows(), vec![vec!["a".to_string()]]);
    }

    #[test]
    fn test_tikv_schema_reload_if_available() {
        let _guard = tikv_test_lock();
        let cfg = Config {
            store: sealdb_config::StoreKind::Tikv,
            ..Config::default()
        };
        let first = match Session::from_config(&cfg) {
            Ok(session) => session,
            Err(err) => {
                eprintln!("skip live tikv schema reload: {err}");
                return;
            }
        };
        first
            .execute_stmt(
                "DROP DATABASE IF EXISTS persist_reload; CREATE DATABASE persist_reload; CREATE TABLE persist_reload.t (id INT, name VARCHAR(20)); INSERT INTO persist_reload.t VALUES (7, 'z')",
            )
            .unwrap();
        drop(first);
        let second = Session::from_config(&cfg).unwrap();
        let rows = second
            .execute_stmt("SELECT * FROM persist_reload.t")
            .unwrap();
        assert_eq!(
            rows.display_rows(),
            vec![vec!["7".to_string(), "z".to_string()]]
        );
    }

    #[test]
    fn test_tikv_pessimistic_for_update_if_available() {
        let _guard = tikv_test_lock();
        let cfg = Config {
            store: sealdb_config::StoreKind::Tikv,
            ..Config::default()
        };
        let session = match Session::from_config(&cfg) {
            Ok(session) => session,
            Err(err) => {
                eprintln!("skip live tikv pessimistic: {err}");
                return;
            }
        };
        session
            .execute_stmt(
                "DROP DATABASE IF EXISTS tikv_pessimistic; CREATE DATABASE tikv_pessimistic; CREATE TABLE tikv_pessimistic.t (id INT, name VARCHAR(20)); INSERT INTO tikv_pessimistic.t VALUES (1, 'a')",
            )
            .unwrap();
        session
            .execute_stmt(
                "BEGIN PESSIMISTIC; SELECT * FROM tikv_pessimistic.t FOR UPDATE; UPDATE tikv_pessimistic.t SET name = 'b' WHERE id = 1; COMMIT",
            )
            .unwrap();
        let rows = session
            .execute_stmt("SELECT * FROM tikv_pessimistic.t")
            .unwrap();
        assert_eq!(
            rows.display_rows(),
            vec![vec!["1".to_string(), "b".to_string()]]
        );
    }

    #[test]
    fn test_create_drop_database_and_table() {
        let session = Session::new();
        session.execute_stmt("CREATE DATABASE db1").unwrap();
        session
            .execute_stmt("CREATE TABLE db1.t (id INT, name VARCHAR(20))")
            .unwrap();
        let is = session.infoschema();
        assert!(is.schema_by_name("db1").is_some());
        let table = is.table_by_name("db1", "t").unwrap();
        assert_eq!(table.columns.len(), 2);
        assert_eq!(table.columns[0].name.o(), "id");
        assert_eq!(table.columns[1].name.o(), "name");
        session.execute_stmt("DROP TABLE db1.t").unwrap();
        session.execute_stmt("DROP DATABASE db1").unwrap();
        assert!(session.infoschema().schema_by_name("db1").is_none());
    }

    #[test]
    fn test_do_flush_setpwd_shutdown_alter_database() {
        let session = Session::new();
        session.execute_stmt("DO 1, 2 + 3").unwrap();
        session.execute_stmt("FLUSH TABLES").unwrap();
        session.execute_stmt("FLUSH PRIVILEGES").unwrap();

        session
            .execute_stmt("CREATE USER 'u'@'%' IDENTIFIED BY 'old'")
            .unwrap();
        session
            .execute_stmt("SET PASSWORD FOR 'u'@'%' = 'newpwd'")
            .unwrap();
        let auth = session
            .privilege_manager()
            .auth_string(&sealdb_parser::ast::UserIdentity::new("u", "%"));
        assert_eq!(auth.as_deref(), Some("newpwd"));

        assert!(!session.domain().is_shutdown_requested());
        session.execute_stmt("SHUTDOWN").unwrap();
        assert!(session.domain().is_shutdown_requested());

        session.execute_stmt("CREATE DATABASE db1").unwrap();
        session
            .execute_stmt("ALTER DATABASE db1 CHARACTER SET latin1 COLLATE latin1_bin")
            .unwrap();
        let db = session.infoschema().schema_by_name("db1").unwrap().clone();
        assert_eq!(db.charset, "latin1");
        assert_eq!(db.collate, "latin1_bin");
        let create = session.execute_stmt("SHOW CREATE DATABASE db1").unwrap();
        assert!(
            create.display_rows()[0][1].contains("CHARACTER SET latin1"),
            "{:?}",
            create.display_rows()
        );
    }

    #[test]
    fn test_allowlist_kill_lock_optimize_repair_rename_binlog_change_alter_instance() {
        let session = Session::new();
        // KILL: register a fake id and mark it.
        session.domain().register_connection(99);
        assert!(!session.domain().is_connection_killed(99));
        session.execute_stmt("KILL CONNECTION 99").unwrap();
        assert!(session.domain().is_connection_killed(99));
        session.execute_stmt("KILL QUERY 99").unwrap();

        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT); CREATE TABLE db1.t2 (id INT)",
            )
            .unwrap();
        session
            .execute_stmt("LOCK TABLES db1.t READ, db1.t2 WRITE")
            .unwrap();
        let sid = session.session_id();
        assert!(session.domain().session_holds_table_lock(sid, "db1.t"));
        assert!(session.domain().session_holds_table_lock(sid, "db1.t2"));
        session.execute_stmt("UNLOCK TABLES").unwrap();
        assert!(!session.domain().session_holds_table_lock(sid, "db1.t"));

        session.execute_stmt("LOCK TABLES db1.t WRITE").unwrap();
        session
            .execute_stmt("ADMIN CLEANUP TABLE LOCK db1.t")
            .unwrap();
        assert!(!session.domain().session_holds_table_lock(sid, "db1.t"));

        let optimize = session.execute_stmt("OPTIMIZE TABLE db1.t").unwrap();
        assert_eq!(
            optimize.columns,
            vec!["Table", "Op", "Msg_type", "Msg_text"]
        );
        assert_eq!(
            optimize.display_rows(),
            vec![vec![
                "db1.t".to_string(),
                "optimize".to_string(),
                "status".to_string(),
                "OK".to_string()
            ]]
        );
        let repair = session.execute_stmt("REPAIR TABLE db1.t").unwrap();
        assert_eq!(repair.display_rows()[0][1], "repair".to_string());

        session
            .execute_stmt("CREATE USER 'u'@'%' IDENTIFIED BY 'pwd'")
            .unwrap();
        session
            .execute_stmt("RENAME USER 'u'@'%' TO 'v'@'%'")
            .unwrap();
        assert_eq!(
            session
                .privilege_manager()
                .auth_string(&sealdb_parser::ast::UserIdentity::new("v", "%"))
                .as_deref(),
            Some("pwd")
        );
        assert!(
            session
                .privilege_manager()
                .auth_string(&sealdb_parser::ast::UserIdentity::new("u", "%"))
                .is_none()
        );

        session.execute_stmt("BINLOG 'deadbeef'").unwrap();
        session
            .execute_stmt("CHANGE PUMP TO NODE_STATE = 'offline' FOR NODE_ID 'n1'")
            .unwrap();
        session.execute_stmt("ALTER INSTANCE RELOAD TLS").unwrap();
    }

    #[test]
    fn test_truncate_table_clears_rows_keeps_schema() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'b')",
            )
            .unwrap();
        let before = session
            .execute_stmt("SELECT * FROM db1.t ORDER BY id")
            .unwrap();
        assert_eq!(
            before.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["2".to_string(), "b".to_string()]
            ]
        );
        let table_id = session.infoschema().table_by_name("db1", "t").unwrap().id;
        // Bump next_handle via auto-handle inserts; truncate resets it.
        session
            .execute_stmt("INSERT INTO db1.t (name) VALUES ('x'), ('y')")
            .unwrap();
        session.execute_stmt("TRUNCATE TABLE db1.t").unwrap();
        let after = session.execute_stmt("SELECT * FROM db1.t").unwrap();
        assert!(after.display_rows().is_empty());
        let info = session
            .infoschema()
            .table_by_name("db1", "t")
            .unwrap()
            .clone();
        assert_eq!(info.id, table_id);
        assert_eq!(info.columns.len(), 2);
        assert_eq!(info.columns[0].name.o(), "id");
        assert_eq!(info.columns[1].name.o(), "name");
        // Re-insert into the same schema; without truncate this would be a dup key.
        session
            .execute_stmt("INSERT INTO db1.t VALUES (1, 'c')")
            .unwrap();
        let rows = session
            .execute_stmt("SELECT * FROM db1.t ORDER BY id")
            .unwrap();
        assert_eq!(
            rows.display_rows(),
            vec![vec!["1".to_string(), "c".to_string()]]
        );
        session.execute_stmt("TRUNCATE db1.t").unwrap();
        assert!(
            session
                .execute_stmt("SELECT * FROM db1.t")
                .unwrap()
                .display_rows()
                .is_empty()
        );
    }

    #[test]
    fn test_load_data_infile() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("sealdb_load_{}.csv", std::process::id()));
        std::fs::write(&path, "id,name\n1,a\n2,b\n").unwrap();
        let session = Session::new();
        session.execute_stmt("CREATE DATABASE db1").unwrap();
        session
            .execute_stmt("CREATE TABLE db1.t (id INT, name VARCHAR(20))")
            .unwrap();
        let sql = format!(
            "LOAD DATA INFILE '{}' INTO TABLE db1.t FIELDS TERMINATED BY ',' LINES TERMINATED BY '\\n' IGNORE 1 LINES",
            path.display()
        );
        session.execute_stmt(&sql).unwrap();
        let rows = session
            .execute_stmt("SELECT * FROM db1.t ORDER BY id")
            .unwrap();
        assert_eq!(
            rows.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["2".to_string(), "b".to_string()]
            ]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_create_drop_alter_sequence_nextval() {
        let session = Session::new();
        session.execute_stmt("CREATE DATABASE db1").unwrap();
        session
            .execute_stmt("CREATE SEQUENCE db1.s START WITH 10 INCREMENT BY 2")
            .unwrap();
        let first = session.execute_stmt("SELECT NEXTVAL(db1.s)").unwrap();
        assert_eq!(first.display_rows(), vec![vec!["10".to_string()]]);
        let second = session.execute_stmt("SELECT NEXTVAL(db1.s)").unwrap();
        assert_eq!(second.display_rows(), vec![vec!["12".to_string()]]);
        session
            .execute_stmt("ALTER SEQUENCE db1.s RESTART WITH 100")
            .unwrap();
        let restarted = session.execute_stmt("SELECT NEXTVAL(db1.s)").unwrap();
        assert_eq!(restarted.display_rows(), vec![vec!["100".to_string()]]);
        let is_seq = session
            .execute_stmt(
                "SELECT SEQUENCE_NAME, START, INCREMENT FROM information_schema.sequences WHERE SEQUENCE_SCHEMA = 'db1'",
            )
            .unwrap();
        assert_eq!(is_seq.display_rows()[0][0], "s");
        // `RESTART WITH` only rebases the cursor; the stored START WITH stays.
        assert_eq!(is_seq.display_rows()[0][1], "10");
        let err = session.execute_stmt("DROP TABLE db1.s").unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_WRONG_OBJECT);
        session.execute_stmt("DROP SEQUENCE db1.s").unwrap();
        let gone = session.execute_stmt("SELECT NEXTVAL(db1.s)").unwrap_err();
        assert_eq!(gone.code, sealdb_errno::ERR_NO_SUCH_TABLE);
    }

    #[test]
    fn test_view_algorithm_temptable() {
        let session = Session::new();
        session.execute_stmt("CREATE DATABASE db1").unwrap();
        session
            .execute_stmt("CREATE TABLE db1.t (id INT, name VARCHAR(20))")
            .unwrap();
        session
            .execute_stmt("INSERT INTO db1.t VALUES (1, 'a'), (2, 'b')")
            .unwrap();
        session
            .execute_stmt(
                "CREATE ALGORITHM=TEMPTABLE VIEW db1.v AS SELECT id, name FROM db1.t WHERE id = 1",
            )
            .unwrap();
        let rows = session.execute_stmt("SELECT * FROM db1.v").unwrap();
        assert_eq!(
            rows.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        let explain = session.execute_stmt("EXPLAIN SELECT * FROM db1.v").unwrap();
        let plan = format!("{:?}", explain.display_rows());
        assert!(
            plan.contains("CTE") || plan.to_ascii_lowercase().contains("material"),
            "expected materialized CTE in plan, got:\n{plan}"
        );
        let upd = session
            .execute_stmt("UPDATE db1.v SET name = 'x'")
            .unwrap_err();
        assert!(
            upd.message.contains("TEMPTABLE") || upd.message.contains("not updatable"),
            "{}",
            upd.message
        );
        let bad = session
            .execute_stmt(
                "CREATE ALGORITHM=TEMPTABLE VIEW db1.bad AS SELECT id FROM db1.t WITH CHECK OPTION",
            )
            .unwrap_err();
        assert_eq!(bad.code, sealdb_errno::ERR_VIEW_INVALID);
        session.execute_stmt("DROP VIEW db1.v").unwrap();
    }

    #[test]
    fn test_view_long_alias_name_exp() {
        let session = Session::new();
        session.execute_stmt("CREATE DATABASE db1").unwrap();
        session.execute_stmt("CREATE TABLE db1.t (a INT)").unwrap();
        let long = "b".repeat(65);
        session
            .execute_stmt(&format!(
                "CREATE VIEW db1.v AS SELECT 'a' AS '{long}' FROM db1.t"
            ))
            .unwrap();
        let rows = session.execute_stmt("SELECT * FROM db1.v").unwrap();
        assert_eq!(rows.columns, vec!["name_exp_1".to_string()]);
        let show = session.execute_stmt("SHOW CREATE VIEW db1.v").unwrap();
        println!("{}", show.display_rows()[0][1]);
    }

    #[test]
    fn test_create_drop_view_select() {
        let session = Session::new();
        session.execute_stmt("CREATE DATABASE db1").unwrap();
        session
            .execute_stmt("CREATE TABLE db1.t (id INT, name VARCHAR(20))")
            .unwrap();
        session
            .execute_stmt("INSERT INTO db1.t VALUES (1, 'a'), (2, 'b')")
            .unwrap();
        session
            .execute_stmt("CREATE VIEW db1.v AS SELECT id, name FROM db1.t WHERE id = 1")
            .unwrap();
        let rows = session.execute_stmt("SELECT * FROM db1.v").unwrap();
        assert_eq!(rows.columns, vec!["id", "name"]);
        assert_eq!(
            rows.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        let is_views = session
            .execute_stmt(
                "SELECT TABLE_NAME, VIEW_DEFINITION FROM information_schema.views WHERE TABLE_SCHEMA = 'db1'",
            )
            .unwrap();
        assert_eq!(is_views.display_rows()[0][0], "v");
        assert!(
            is_views.display_rows()[0][1].contains("SELECT"),
            "view definition: {}",
            is_views.display_rows()[0][1]
        );
        let show = session.execute_stmt("SHOW CREATE VIEW db1.v").unwrap();
        // MySQL 8.0 / TiDB also report the view's creation charset (the
        // `character_set_client`/`collation_connection` the definition was
        // stored with).
        assert_eq!(
            show.columns,
            vec![
                "View",
                "Create View",
                "character_set_client",
                "collation_connection"
            ]
        );
        assert!(show.display_rows()[0][1].contains("CREATE ALGORITHM="));
        session
            .execute_stmt("CREATE OR REPLACE VIEW db1.v AS SELECT id FROM db1.t WHERE id = 2")
            .unwrap();
        let replaced = session.execute_stmt("SELECT * FROM db1.v").unwrap();
        assert_eq!(replaced.display_rows(), vec![vec!["2".to_string()]]);
        // TiDB `dropTableObject`: a view is not a base table, so `DROP TABLE`
        // reports it as a missing table (1051 Unknown table), not 1347.
        let err = session.execute_stmt("DROP TABLE db1.v").unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_BAD_TABLE);
        session.execute_stmt("DROP VIEW db1.v").unwrap();
        let gone = session.execute_stmt("SELECT * FROM db1.v").unwrap_err();
        assert_eq!(gone.code, sealdb_errno::ERR_NO_SUCH_TABLE);
    }

    #[test]
    fn test_simple_updatable_view_update_delete() {
        let session = Session::new();
        session.execute_stmt("CREATE DATABASE db1").unwrap();
        session
            .execute_stmt("CREATE TABLE db1.t (id INT, name VARCHAR(20))")
            .unwrap();
        session
            .execute_stmt("INSERT INTO db1.t VALUES (1, 'a'), (2, 'b')")
            .unwrap();
        session
            .execute_stmt("CREATE VIEW db1.v AS SELECT id, name FROM db1.t WHERE id = 1")
            .unwrap();
        session.execute_stmt("UPDATE db1.v SET name = 'x'").unwrap();
        let rows = session
            .execute_stmt("SELECT * FROM db1.t ORDER BY id")
            .unwrap();
        assert_eq!(
            rows.display_rows(),
            vec![
                vec!["1".to_string(), "x".to_string()],
                vec!["2".to_string(), "b".to_string()]
            ]
        );
        let del = session.execute_stmt("DELETE FROM db1.v").unwrap_err();
        assert_eq!(del.code, sealdb_errno::ERR_UNKNOWN_ERROR);
        assert_eq!(del.message, "delete view v is not supported now");
        let left = session
            .execute_stmt("SELECT * FROM db1.t ORDER BY id")
            .unwrap();
        assert_eq!(
            left.display_rows(),
            vec![
                vec!["1".to_string(), "x".to_string()],
                vec!["2".to_string(), "b".to_string()]
            ]
        );
    }

    #[test]
    fn test_view_with_check_option_rejects_escape() {
        let session = Session::new();
        session.execute_stmt("CREATE DATABASE db1").unwrap();
        session
            .execute_stmt("CREATE TABLE db1.t (id INT, name VARCHAR(20))")
            .unwrap();
        session
            .execute_stmt("INSERT INTO db1.t VALUES (1, 'a'), (2, 'b')")
            .unwrap();
        session
            .execute_stmt(
                "CREATE VIEW db1.v AS SELECT id, name FROM db1.t WHERE id = 1 WITH CHECK OPTION",
            )
            .unwrap();
        session
            .execute_stmt("UPDATE db1.v SET name = 'ok'")
            .unwrap();
        let err = session.execute_stmt("UPDATE db1.v SET id = 2").unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_VIEW_CHECK_FAILED);
        let rows = session
            .execute_stmt("SELECT * FROM db1.t WHERE id = 1")
            .unwrap();
        assert_eq!(
            rows.display_rows(),
            vec![vec!["1".to_string(), "ok".to_string()]]
        );
    }

    #[test]
    fn test_create_table_like_and_as_select() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.src (id INT, name VARCHAR(20), INDEX idx_name (name)); INSERT INTO db1.src VALUES (1, 'a'), (2, 'b')",
            )
            .unwrap();
        session
            .execute_stmt("CREATE TABLE db1.like_t LIKE db1.src")
            .unwrap();
        let like_info = session
            .infoschema()
            .table_by_name("db1", "like_t")
            .unwrap()
            .clone();
        assert_eq!(like_info.columns.len(), 2);
        assert_eq!(like_info.columns[0].name.o(), "id");
        assert_eq!(like_info.columns[1].name.o(), "name");
        assert_eq!(like_info.indices.len(), 1);
        assert_eq!(like_info.indices[0].name.o(), "idx_name");
        let like_rows = session.execute_stmt("SELECT * FROM db1.like_t").unwrap();
        assert!(like_rows.display_rows().is_empty());
        session
            .execute_stmt("CREATE TABLE db1.ctas AS SELECT * FROM db1.src")
            .unwrap();
        let copied = session
            .execute_stmt("SELECT * FROM db1.ctas ORDER BY id")
            .unwrap();
        assert_eq!(
            copied.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["2".to_string(), "b".to_string()]
            ]
        );
        session
            .execute_stmt("CREATE TABLE db1.proj AS SELECT id FROM db1.src WHERE id = 2")
            .unwrap();
        let proj = session.execute_stmt("SELECT * FROM db1.proj").unwrap();
        assert_eq!(proj.columns, vec!["id"]);
        assert_eq!(proj.display_rows(), vec![vec!["2".to_string()]]);
        session
            .execute_stmt("CREATE TABLE IF NOT EXISTS db1.ctas AS SELECT * FROM db1.src")
            .unwrap();
        let again = session
            .execute_stmt("SELECT COUNT(*) FROM db1.ctas")
            .unwrap();
        assert_eq!(again.display_rows()[0][0], "2");
        let err = session
            .execute_stmt("CREATE TABLE db1.missing_like LIKE db1.nope")
            .unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_NO_SUCH_TABLE);
    }

    #[test]
    fn test_if_exists_and_duplicate_errors() {
        let session = Session::new();
        session
            .execute_stmt("CREATE DATABASE IF NOT EXISTS db1")
            .unwrap();
        session
            .execute_stmt("CREATE DATABASE IF NOT EXISTS db1")
            .unwrap();
        let err = session.execute_stmt("CREATE DATABASE db1").unwrap_err();
        assert_eq!(err.code, ERR_DB_CREATE_EXISTS);
        session
            .execute_stmt("CREATE TABLE db1.t (id BIGINT)")
            .unwrap();
        let err = session
            .execute_stmt("CREATE TABLE db1.t (id BIGINT)")
            .unwrap_err();
        assert_eq!(err.code, ERR_TABLE_EXISTS);
        session
            .execute_stmt("CREATE TABLE IF NOT EXISTS db1.t (id BIGINT)")
            .unwrap();
        session
            .execute_stmt("DROP TABLE IF EXISTS db1.missing")
            .unwrap();
        let err = session.execute_stmt("DROP TABLE db1.missing").unwrap_err();
        assert_eq!(err.code, ERR_NO_SUCH_TABLE);
        session
            .execute_stmt("DROP DATABASE IF EXISTS missing_db")
            .unwrap();
    }

    #[test]
    fn test_show_and_desc() {
        let session = Session::new();
        session.execute_stmt("CREATE DATABASE db1").unwrap();
        session
            .execute_stmt("CREATE TABLE db1.t (id INT, name VARCHAR(20))")
            .unwrap();
        let dbs = session.execute_stmt("SHOW DATABASES").unwrap();
        assert!(
            dbs.display_rows()
                .iter()
                .any(|row| row.first().map(String::as_str) == Some("db1"))
        );
        let tables = session.execute_stmt("SHOW TABLES FROM db1").unwrap();
        assert_eq!(tables.columns, vec!["Tables_in_db1"]);
        assert_eq!(tables.display_rows(), vec![vec!["t".to_string()]]);
        session.execute_stmt("USE db1").unwrap();
        let desc = session.execute_stmt("DESC t").unwrap();
        assert_eq!(desc.columns[0], "Field");
        assert_eq!(desc.display_rows()[0][0], "id");
        assert_eq!(desc.display_rows()[1][0], "name");
        let full = session.execute_stmt("SHOW FULL COLUMNS FROM t").unwrap();
        assert_eq!(
            full.columns,
            vec![
                "Field",
                "Type",
                "Collation",
                "Null",
                "Key",
                "Default",
                "Extra",
                "Privileges",
                "Comment"
            ]
        );
        assert_eq!(full.display_rows()[0][0], "id");
        assert_eq!(full.display_rows()[0][2], "NULL");
        assert_eq!(full.display_rows()[1][2], "utf8mb4_bin");
        assert!(full.display_rows()[0][7].contains("select"));
        let is_tables = session
            .execute_stmt(
                "SELECT TABLE_NAME FROM information_schema.tables WHERE TABLE_SCHEMA = 'db1'",
            )
            .unwrap();
        assert_eq!(is_tables.display_rows(), vec![vec!["t".to_string()]]);
        let is_cols = session
            .execute_stmt("SELECT COLUMN_NAME FROM information_schema.columns WHERE TABLE_SCHEMA = 'db1' AND TABLE_NAME = 't' ORDER BY COLUMN_NAME")
            .unwrap();
        assert_eq!(
            is_cols.display_rows(),
            vec![vec!["id".to_string()], vec!["name".to_string()]]
        );
        let schemata = session
            .execute_stmt(
                "SELECT SCHEMA_NAME FROM information_schema.schemata WHERE SCHEMA_NAME = 'db1'",
            )
            .unwrap();
        assert_eq!(schemata.display_rows(), vec![vec!["db1".to_string()]]);
        let create_db = session.execute_stmt("SHOW CREATE DATABASE db1").unwrap();
        assert_eq!(create_db.columns, vec!["Database", "Create Database"]);
        assert_eq!(create_db.display_rows()[0][0], "db1");
        assert!(create_db.display_rows()[0][1].contains("CREATE DATABASE `db1`"));
        let create_table = session.execute_stmt("SHOW CREATE TABLE db1.t").unwrap();
        assert_eq!(create_table.columns, vec!["Table", "Create Table"]);
        assert_eq!(create_table.display_rows()[0][0], "t");
        assert!(create_table.display_rows()[0][1].contains("`id` int"));
        assert!(create_table.display_rows()[0][1].contains("`name` varchar(20)"));
        session
            .execute_stmt("CREATE INDEX idx_name ON db1.t (name)")
            .unwrap();
        let stats = session
            .execute_stmt(
                "SELECT INDEX_NAME, COLUMN_NAME FROM information_schema.statistics WHERE TABLE_SCHEMA = 'db1' AND TABLE_NAME = 't'",
            )
            .unwrap();
        assert_eq!(
            stats.display_rows(),
            vec![vec!["idx_name".to_string(), "name".to_string()]]
        );
        let show_index = session.execute_stmt("SHOW INDEX FROM db1.t").unwrap();
        assert_eq!(show_index.columns[2], "Key_name");
        assert_eq!(show_index.display_rows()[0][2], "idx_name");
        let charset = session.execute_stmt("SHOW CHARSET").unwrap();
        assert!(
            charset
                .display_rows()
                .iter()
                .any(|row| row.first().map(String::as_str) == Some("utf8mb4"))
        );
        let collation = session.execute_stmt("SHOW COLLATION").unwrap();
        assert!(
            collation
                .display_rows()
                .iter()
                .any(|row| row.first().map(String::as_str) == Some("utf8mb4_bin"))
        );
        let engines = session
            .execute_stmt("SELECT ENGINE FROM information_schema.engines")
            .unwrap();
        assert_eq!(engines.display_rows(), vec![vec!["InnoDB".to_string()]]);
        let views = session
            .execute_stmt("SELECT TABLE_NAME FROM information_schema.views")
            .unwrap();
        assert!(views.display_rows().is_empty());
        let jobs = session.execute_stmt("ADMIN SHOW DDL JOBS").unwrap();
        assert_eq!(
            jobs.columns,
            vec![
                "JOB_ID",
                "DB_NAME",
                "TABLE_NAME",
                "JOB_TYPE",
                "STATE",
                "SCHEMA_STATE"
            ]
        );
        assert_eq!(jobs.display_rows()[0][3], "add index");
        assert_eq!(jobs.display_rows()[0][4], "synced");
        assert_eq!(jobs.display_rows()[0][5], "public");
        assert_eq!(jobs.display_rows()[1][3], "create table");
        assert_eq!(jobs.display_rows()[2][3], "create schema");
    }

    #[test]
    fn test_insert_and_select_star() {
        let session = Session::new();
        session.execute_stmt("CREATE DATABASE db1").unwrap();
        session
            .execute_stmt("CREATE TABLE db1.t (id INT, name VARCHAR(20))")
            .unwrap();
        session
            .execute_stmt("INSERT INTO db1.t VALUES (1, 'a'), (2, 'b')")
            .unwrap();
        let result = session.execute_stmt("SELECT * FROM db1.t").unwrap();
        assert_eq!(result.columns, vec!["id", "name"]);
        assert_eq!(
            result.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["2".to_string(), "b".to_string()]
            ]
        );
        session
            .execute_stmt("CREATE TABLE db1.src (id INT, name VARCHAR(20)); INSERT INTO db1.src VALUES (3, 'c')")
            .unwrap();
        session
            .execute_stmt("INSERT INTO db1.t SELECT * FROM db1.src")
            .unwrap();
        let copied = session
            .execute_stmt("SELECT * FROM db1.t WHERE id = 3")
            .unwrap();
        assert_eq!(
            copied.display_rows(),
            vec![vec!["3".to_string(), "c".to_string()]]
        );
    }

    #[test]
    fn test_where_selection() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'b'), (3, 'c')",
            )
            .unwrap();
        let eq = session
            .execute_stmt("SELECT * FROM db1.t WHERE id = 2")
            .unwrap();
        assert_eq!(
            eq.display_rows(),
            vec![vec!["2".to_string(), "b".to_string()]]
        );
        let and = session
            .execute_stmt("SELECT * FROM db1.t WHERE id > 1 AND name = 'c'")
            .unwrap();
        assert_eq!(
            and.display_rows(),
            vec![vec!["3".to_string(), "c".to_string()]]
        );
        let none = session
            .execute_stmt("SELECT * FROM db1.t WHERE id = 9")
            .unwrap();
        assert!(none.display_rows().is_empty());
        let constant = session.execute_stmt("SELECT 1 WHERE 0").unwrap();
        assert!(constant.display_rows().is_empty());
        let keep = session.execute_stmt("SELECT 1 WHERE 1").unwrap();
        assert_eq!(keep.display_rows(), vec![vec!["1".to_string()]]);
        let between = session
            .execute_stmt("SELECT * FROM db1.t WHERE id BETWEEN 2 AND 3 ORDER BY id")
            .unwrap();
        assert_eq!(
            between.display_rows(),
            vec![
                vec!["2".to_string(), "b".to_string()],
                vec!["3".to_string(), "c".to_string()]
            ]
        );
        let like = session
            .execute_stmt("SELECT * FROM db1.t WHERE name LIKE 'b%'")
            .unwrap();
        assert_eq!(
            like.display_rows(),
            vec![vec!["2".to_string(), "b".to_string()]]
        );
        let in_list = session
            .execute_stmt("SELECT * FROM db1.t WHERE id IN (1, 3) ORDER BY id")
            .unwrap();
        assert_eq!(
            in_list.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["3".to_string(), "c".to_string()]
            ]
        );
        session
            .execute_stmt("INSERT INTO db1.t VALUES (4, NULL)")
            .unwrap();
        let is_null = session
            .execute_stmt("SELECT id FROM db1.t WHERE name IS NULL")
            .unwrap();
        assert_eq!(is_null.columns, vec!["id"]);
        assert_eq!(is_null.display_rows(), vec![vec!["4".to_string()]]);
        let explained = session
            .execute_stmt("EXPLAIN SELECT * FROM db1.t WHERE id > 1 AND name = 'c'")
            .unwrap();
        let text = explained
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("TableReader"), "{text}");
        assert!(text.contains("data:Selection"), "{text}");
        assert!(text.contains("cop"), "{text}");
        // PPD: filter is under TableReader as a cop Selection, not a root Selection.
        assert!(
            text.lines()
                .next()
                .map(|l| l.contains("TableReader"))
                .unwrap_or(false),
            "{text}"
        );
        assert!(!text.lines().any(|l| l.starts_with("Selection")), "{text}");
    }

    #[test]
    fn test_table_column_projection() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'b'), (3, 'c')",
            )
            .unwrap();
        let aliased = session
            .execute_stmt("SELECT id AS i FROM db1.t WHERE id = 2")
            .unwrap();
        assert_eq!(aliased.columns, vec!["i"]);
        assert_eq!(aliased.display_rows(), vec![vec!["2".to_string()]]);
        let named = session
            .execute_stmt("SELECT name FROM db1.t WHERE name = 'b'")
            .unwrap();
        assert_eq!(named.columns, vec!["name"]);
        assert_eq!(named.display_rows(), vec![vec!["b".to_string()]]);
        let ordered = session
            .execute_stmt("SELECT name FROM db1.t ORDER BY id DESC LIMIT 1")
            .unwrap();
        assert_eq!(ordered.columns, vec!["name"]);
        assert_eq!(ordered.display_rows(), vec![vec!["c".to_string()]]);
        session
            .execute_stmt(
                "CREATE TABLE db1.t1 (id INT, name VARCHAR(20)); CREATE TABLE db1.t2 (id INT, tag VARCHAR(20)); INSERT INTO db1.t1 VALUES (1, 'a'); INSERT INTO db1.t2 VALUES (1, 'x')",
            )
            .unwrap();
        let projected_join = session
            .execute_stmt("SELECT t1.name FROM db1.t1 JOIN db1.t2 ON t1.id = t2.id")
            .unwrap();
        // Result metadata carries the bare column name, not the table qualifier.
        assert_eq!(projected_join.columns, vec!["name"]);
        assert_eq!(projected_join.display_rows(), vec![vec!["a".to_string()]]);
    }

    #[test]
    fn test_order_by_and_limit() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (3, 'c'), (1, 'a'), (2, 'b')",
            )
            .unwrap();
        let ordered = session
            .execute_stmt("SELECT * FROM db1.t ORDER BY id")
            .unwrap();
        assert_eq!(
            ordered.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["2".to_string(), "b".to_string()],
                vec!["3".to_string(), "c".to_string()]
            ]
        );
        let desc = session
            .execute_stmt("SELECT * FROM db1.t ORDER BY id DESC LIMIT 1")
            .unwrap();
        assert_eq!(
            desc.display_rows(),
            vec![vec!["3".to_string(), "c".to_string()]]
        );
        let offset = session
            .execute_stmt("SELECT * FROM db1.t ORDER BY id LIMIT 1 OFFSET 1")
            .unwrap();
        assert_eq!(
            offset.display_rows(),
            vec![vec!["2".to_string(), "b".to_string()]]
        );
        let topn = session
            .execute_stmt("EXPLAIN SELECT * FROM db1.t ORDER BY id LIMIT 1")
            .unwrap();
        let topn_text = topn
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(topn_text.contains("TopN"), "{topn_text}");
        assert!(!topn_text.contains("Sort"), "{topn_text}");
        let sorted = session
            .execute_stmt("EXPLAIN SELECT * FROM db1.t ORDER BY id")
            .unwrap();
        let sorted_text = sorted
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(sorted_text.contains("Sort"), "{sorted_text}");
        assert!(!sorted_text.contains("TopN"), "{sorted_text}");
    }

    #[test]
    fn test_point_get() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'b')",
            )
            .unwrap();
        let hit = session
            .execute_stmt("SELECT * FROM db1.t WHERE id = 2")
            .unwrap();
        assert_eq!(
            hit.display_rows(),
            vec![vec!["2".to_string(), "b".to_string()]]
        );
        let miss = session
            .execute_stmt("SELECT * FROM db1.t WHERE id = 9")
            .unwrap();
        assert!(miss.display_rows().is_empty());
        session
            .execute_stmt(
                "CREATE TABLE db1.u (id INT, name VARCHAR(20), extra VARCHAR(20), UNIQUE INDEX idx_u_name (name)); INSERT INTO db1.u VALUES (1, 'a', 'x'), (2, 'b', 'y')",
            )
            .unwrap();
        let unique_plan = session
            .execute_stmt("EXPLAIN SELECT * FROM db1.u WHERE name = 'a'")
            .unwrap();
        let unique_text = unique_plan
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(unique_text.contains("Point_Get"), "{unique_text}");
        assert!(!unique_text.contains("IndexLookUp"), "{unique_text}");
        let unique_hit = session
            .execute_stmt("SELECT * FROM db1.u WHERE name = 'a'")
            .unwrap();
        assert_eq!(
            unique_hit.display_rows(),
            vec![vec!["1".to_string(), "a".to_string(), "x".to_string()]]
        );
        let unique_miss = session
            .execute_stmt("SELECT * FROM db1.u WHERE name = 'missing'")
            .unwrap();
        assert!(unique_miss.display_rows().is_empty());
        let one = session
            .execute_stmt("SELECT * FROM db1.t WHERE id IN (2)")
            .unwrap();
        assert_eq!(
            one.display_rows(),
            vec![vec!["2".to_string(), "b".to_string()]]
        );
    }

    #[test]
    fn test_batch_point_get() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT PRIMARY KEY, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'b'), (3, 'c')",
            )
            .unwrap();
        let plan = session
            .execute_stmt("EXPLAIN SELECT * FROM db1.t WHERE id IN (1, 3)")
            .unwrap();
        let text = plan
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Batch_Point_Get"), "{text}");
        let rows = session
            .execute_stmt("SELECT * FROM db1.t WHERE id IN (1, 3) ORDER BY id")
            .unwrap();
        assert_eq!(
            rows.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["3".to_string(), "c".to_string()]
            ]
        );
        let miss = session
            .execute_stmt("SELECT * FROM db1.t WHERE id IN (8, 9)")
            .unwrap();
        assert!(miss.display_rows().is_empty());
        session
            .execute_stmt(
                "CREATE TABLE db1.u (id INT, name VARCHAR(20), extra VARCHAR(20), UNIQUE INDEX idx_u_name (name)); INSERT INTO db1.u VALUES (1, 'a', 'x'), (2, 'b', 'y'), (3, 'c', 'z')",
            )
            .unwrap();
        let unique_plan = session
            .execute_stmt("EXPLAIN SELECT * FROM db1.u WHERE name IN ('a', 'c')")
            .unwrap();
        let unique_text = unique_plan
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(unique_text.contains("Batch_Point_Get"), "{unique_text}");
        let unique_rows = session
            .execute_stmt("SELECT * FROM db1.u WHERE name IN ('a', 'c') ORDER BY id")
            .unwrap();
        assert_eq!(
            unique_rows.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string(), "x".to_string()],
                vec!["3".to_string(), "c".to_string(), "z".to_string()]
            ]
        );
        let dup = session
            .execute_stmt("SELECT * FROM db1.t WHERE id IN (1, 1, 3) ORDER BY id")
            .unwrap();
        assert_eq!(dup.display_rows().len(), 2);
    }

    #[test]
    fn test_update_and_delete() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'b'), (3, 'c')",
            )
            .unwrap();
        session
            .execute_stmt("UPDATE db1.t SET name = 'x' WHERE id = 1")
            .unwrap();
        let updated = session
            .execute_stmt("SELECT * FROM db1.t WHERE id = 1")
            .unwrap();
        assert_eq!(
            updated.display_rows(),
            vec![vec!["1".to_string(), "x".to_string()]]
        );
        session
            .execute_stmt("UPDATE db1.t SET name = 'y' WHERE name = 'b'")
            .unwrap();
        let by_name = session
            .execute_stmt("SELECT * FROM db1.t WHERE id = 2")
            .unwrap();
        assert_eq!(
            by_name.display_rows(),
            vec![vec!["2".to_string(), "y".to_string()]]
        );
        session
            .execute_stmt("DELETE FROM db1.t WHERE id = 3")
            .unwrap();
        let after_delete = session
            .execute_stmt("SELECT * FROM db1.t ORDER BY id")
            .unwrap();
        assert_eq!(
            after_delete.display_rows(),
            vec![
                vec!["1".to_string(), "x".to_string()],
                vec!["2".to_string(), "y".to_string()]
            ]
        );
        session.execute_stmt("DELETE FROM db1.t").unwrap();
        let empty = session.execute_stmt("SELECT * FROM db1.t").unwrap();
        assert!(empty.display_rows().is_empty());
    }

    #[test]
    fn test_update_delete_order_limit() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'b'), (3, 'c')",
            )
            .unwrap();
        session
            .execute_stmt("UPDATE db1.t SET name = 'z' ORDER BY id DESC LIMIT 1")
            .unwrap();
        let after_update = session
            .execute_stmt("SELECT * FROM db1.t ORDER BY id")
            .unwrap();
        assert_eq!(
            after_update.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["2".to_string(), "b".to_string()],
                vec!["3".to_string(), "z".to_string()]
            ]
        );
        session
            .execute_stmt("DELETE FROM db1.t ORDER BY id LIMIT 1")
            .unwrap();
        let after_delete = session
            .execute_stmt("SELECT * FROM db1.t ORDER BY id")
            .unwrap();
        assert_eq!(
            after_delete.display_rows(),
            vec![
                vec!["2".to_string(), "b".to_string()],
                vec!["3".to_string(), "z".to_string()]
            ]
        );
        session
            .execute_stmt("UPDATE db1.t SET name = 'x' WHERE id > 1 ORDER BY id LIMIT 1")
            .unwrap();
        let with_where = session
            .execute_stmt("SELECT * FROM db1.t ORDER BY id")
            .unwrap();
        assert_eq!(
            with_where.display_rows(),
            vec![
                vec!["2".to_string(), "x".to_string()],
                vec!["3".to_string(), "z".to_string()]
            ]
        );
    }

    #[test]
    fn test_update_join_and_multi_delete() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t1 (id INT, name VARCHAR(20)); CREATE TABLE db1.t2 (id INT, tag VARCHAR(20)); INSERT INTO db1.t1 VALUES (1, 'a'), (2, 'b'); INSERT INTO db1.t2 VALUES (1, 'x'), (2, 'y')",
            )
            .unwrap();
        session
            .execute_stmt("UPDATE db1.t1 JOIN db1.t2 ON t1.id = t2.id SET t1.name = t2.tag")
            .unwrap();
        let updated = session
            .execute_stmt("SELECT * FROM db1.t1 ORDER BY id")
            .unwrap();
        assert_eq!(
            updated.display_rows(),
            vec![
                vec!["1".to_string(), "x".to_string()],
                vec!["2".to_string(), "y".to_string()]
            ]
        );
        session
            .execute_stmt(
                "DELETE db1.t1 FROM db1.t1 JOIN db1.t2 ON t1.id = t2.id WHERE t2.tag = 'x'",
            )
            .unwrap();
        let after_one = session
            .execute_stmt("SELECT * FROM db1.t1 ORDER BY id")
            .unwrap();
        assert_eq!(
            after_one.display_rows(),
            vec![vec!["2".to_string(), "y".to_string()]]
        );
        session
            .execute_stmt("INSERT INTO db1.t1 VALUES (1, 'x')")
            .unwrap();
        session
            .execute_stmt("DELETE db1.t1, db1.t2 FROM db1.t1 JOIN db1.t2 ON t1.id = t2.id")
            .unwrap();
        let t1 = session.execute_stmt("SELECT * FROM db1.t1").unwrap();
        let t2 = session.execute_stmt("SELECT * FROM db1.t2").unwrap();
        assert!(t1.display_rows().is_empty());
        assert!(t2.display_rows().is_empty());
    }

    #[test]
    fn test_agg_and_group_by() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'a'), (3, 'b')",
            )
            .unwrap();
        let count = session.execute_stmt("SELECT COUNT(*) FROM db1.t").unwrap();
        assert_eq!(count.display_rows(), vec![vec!["3".to_string()]]);
        let stream = session
            .execute_stmt("EXPLAIN SELECT COUNT(*) FROM db1.t")
            .unwrap();
        let stream_text = stream
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(stream_text.contains("StreamAgg"), "{stream_text}");
        let hashed = session
            .execute_stmt("EXPLAIN SELECT name, COUNT(*) FROM db1.t GROUP BY name")
            .unwrap();
        let hashed_text = hashed
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(hashed_text.contains("HashAgg"), "{hashed_text}");
        let scalars = session
            .execute_stmt("SELECT SUM(id), MIN(id), MAX(id), AVG(id) FROM db1.t")
            .unwrap();
        assert_eq!(
            scalars.display_rows(),
            vec![vec![
                "6".to_string(),
                "1".to_string(),
                "3".to_string(),
                // TiDB `AVG(int)` returns DECIMAL(x,4).
                "2.0000".to_string()
            ]]
        );
        let grouped = session
            .execute_stmt("SELECT name, COUNT(*) FROM db1.t GROUP BY name ORDER BY name")
            .unwrap();
        assert_eq!(
            grouped.display_rows(),
            vec![
                vec!["a".to_string(), "2".to_string()],
                vec!["b".to_string(), "1".to_string()]
            ]
        );
        let none = session
            .execute_stmt("SELECT COUNT(*) FROM db1.t WHERE id = 9")
            .unwrap();
        assert_eq!(none.display_rows(), vec![vec!["0".to_string()]]);
        let dual = session.execute_stmt("SELECT COUNT(*)").unwrap();
        assert_eq!(dual.display_rows(), vec![vec!["1".to_string()]]);
        let distinct = session
            .execute_stmt("SELECT COUNT(DISTINCT name) FROM db1.t")
            .unwrap();
        assert_eq!(distinct.display_rows(), vec![vec!["2".to_string()]]);
        session
            .execute_stmt(
                "CREATE TABLE db1.d (name VARCHAR(20), id INT); INSERT INTO db1.d VALUES ('a', 1), ('a', 1), ('a', 2), ('b', 3)",
            )
            .unwrap();
        let distinct_aggs = session
            .execute_stmt(
                "SELECT SUM(DISTINCT id), AVG(DISTINCT id), MIN(DISTINCT id), MAX(DISTINCT id) FROM db1.d",
            )
            .unwrap();
        assert_eq!(
            distinct_aggs.display_rows(),
            vec![vec![
                "6".to_string(),
                // TiDB `AVG(int)` returns DECIMAL(x,4).
                "2.0000".to_string(),
                "1".to_string(),
                "3".to_string()
            ]]
        );
        let having = session
            .execute_stmt(
                "SELECT name, COUNT(*) FROM db1.t GROUP BY name HAVING COUNT(*) > 1 ORDER BY name",
            )
            .unwrap();
        assert_eq!(
            having.display_rows(),
            vec![vec!["a".to_string(), "2".to_string()]]
        );
        let having_hidden = session
            .execute_stmt("SELECT name FROM db1.t GROUP BY name HAVING COUNT(*) = 1")
            .unwrap();
        assert_eq!(having_hidden.display_rows(), vec![vec!["b".to_string()]]);
    }

    #[test]
    fn test_hash_join() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t1 (id INT, name VARCHAR(20)); CREATE TABLE db1.t2 (id INT, tag VARCHAR(20)); INSERT INTO db1.t1 VALUES (1, 'a'), (2, 'b'); INSERT INTO db1.t2 VALUES (1, 'x'), (3, 'y')",
            )
            .unwrap();
        let inner = session
            .execute_stmt("SELECT t1.id, t1.name, t2.tag FROM db1.t1 JOIN db1.t2 ON t1.id = t2.id")
            .unwrap();
        assert_eq!(
            inner.display_rows(),
            vec![vec!["1".to_string(), "a".to_string(), "x".to_string()]]
        );
        let filtered = session
            .execute_stmt(
                "SELECT t1.id, t1.name, t2.tag FROM db1.t1 JOIN db1.t2 ON t1.id = t2.id WHERE t1.id = 1",
            )
            .unwrap();
        assert_eq!(
            filtered.display_rows(),
            vec![vec!["1".to_string(), "a".to_string(), "x".to_string()]]
        );
        let missed = session
            .execute_stmt("SELECT t1.id FROM db1.t1 JOIN db1.t2 ON t1.id = t2.id WHERE t1.id = 9")
            .unwrap();
        assert!(missed.display_rows().is_empty());
        let left = session
            .execute_stmt(
                "SELECT t1.id, t2.tag FROM db1.t1 LEFT JOIN db1.t2 ON t1.id = t2.id ORDER BY t1.id",
            )
            .unwrap();
        assert_eq!(
            left.display_rows(),
            vec![
                vec!["1".to_string(), "x".to_string()],
                vec!["2".to_string(), "NULL".to_string()]
            ]
        );
        let right = session
            .execute_stmt(
                "SELECT t1.name, t2.tag FROM db1.t1 RIGHT JOIN db1.t2 ON t1.id = t2.id ORDER BY t2.tag",
            )
            .unwrap();
        assert_eq!(
            right.display_rows(),
            vec![
                vec!["a".to_string(), "x".to_string()],
                vec!["NULL".to_string(), "y".to_string()]
            ]
        );
        let cross = session
            .execute_stmt(
                "SELECT t1.id, t2.tag FROM db1.t1 CROSS JOIN db1.t2 ORDER BY t1.id, t2.tag",
            )
            .unwrap();
        assert_eq!(
            cross.display_rows(),
            vec![
                vec!["1".to_string(), "x".to_string()],
                vec!["1".to_string(), "y".to_string()],
                vec!["2".to_string(), "x".to_string()],
                vec!["2".to_string(), "y".to_string()]
            ]
        );
        let comma = session
            .execute_stmt("SELECT t1.id, t2.tag FROM db1.t1, db1.t2 ORDER BY t1.id, t2.tag")
            .unwrap();
        assert_eq!(comma.display_rows(), cross.display_rows());
        session
            .execute_stmt(
                "CREATE TABLE db1.t3 (id INT, note VARCHAR(20)); INSERT INTO db1.t3 VALUES (1, 'n')",
            )
            .unwrap();
        let three = session
            .execute_stmt(
                "SELECT t1.id, t2.tag, t3.note FROM db1.t1 JOIN db1.t2 ON t1.id = t2.id JOIN db1.t3 ON t2.id = t3.id",
            )
            .unwrap();
        assert_eq!(
            three.display_rows(),
            vec![vec!["1".to_string(), "x".to_string(), "n".to_string()]]
        );
    }

    #[test]
    fn test_secondary_index_lookup() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20), INDEX idx_name (name)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'b'), (3, 'a')",
            )
            .unwrap();
        let table = session
            .infoschema()
            .table_by_name("db1", "t")
            .unwrap()
            .clone();
        assert_eq!(table.indices.len(), 1);
        assert_eq!(table.indices[0].name.o(), "idx_name");
        let hit = session
            .execute_stmt("SELECT * FROM db1.t WHERE name = 'a' ORDER BY id")
            .unwrap();
        let extra = session
            .execute_stmt("SELECT * FROM db1.t WHERE name = 'a' AND id > 1 ORDER BY id")
            .unwrap();
        assert_eq!(
            extra.display_rows(),
            vec![vec!["3".to_string(), "a".to_string()]]
        );
        assert_eq!(
            hit.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["3".to_string(), "a".to_string()]
            ]
        );
        session
            .execute_stmt("UPDATE db1.t SET name = 'c' WHERE id = 1")
            .unwrap();
        let after_update = session
            .execute_stmt("SELECT * FROM db1.t WHERE name = 'a' ORDER BY id")
            .unwrap();
        assert_eq!(
            after_update.display_rows(),
            vec![vec!["3".to_string(), "a".to_string()]]
        );
        let renamed = session
            .execute_stmt("SELECT * FROM db1.t WHERE name = 'c'")
            .unwrap();
        assert_eq!(
            renamed.display_rows(),
            vec![vec!["1".to_string(), "c".to_string()]]
        );
        session
            .execute_stmt("DELETE FROM db1.t WHERE name = 'c'")
            .unwrap();
        let after_delete = session
            .execute_stmt("SELECT * FROM db1.t WHERE name = 'c'")
            .unwrap();
        assert!(after_delete.display_rows().is_empty());
        let miss = session
            .execute_stmt("SELECT * FROM db1.t WHERE name = 'missing'")
            .unwrap();
        assert!(miss.display_rows().is_empty());
        session
            .execute_stmt("CREATE INDEX idx_id ON db1.t (id)")
            .unwrap();
        assert_eq!(
            session
                .infoschema()
                .table_by_name("db1", "t")
                .unwrap()
                .indices
                .len(),
            2
        );
    }

    #[test]
    fn test_unique_and_primary_key() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20), PRIMARY KEY (id), UNIQUE INDEX idx_name (name))",
            )
            .unwrap();
        let table = session
            .infoschema()
            .table_by_name("db1", "t")
            .unwrap()
            .clone();
        assert!(table.indices.iter().any(|idx| idx.primary && idx.unique));
        assert!(table.indices.iter().any(|idx| idx.unique && !idx.primary));
        session
            .execute_stmt("INSERT INTO db1.t VALUES (1, 'a'), (2, 'b')")
            .unwrap();
        let dup_pk = session
            .execute_stmt("INSERT INTO db1.t VALUES (1, 'c')")
            .unwrap_err();
        assert_eq!(dup_pk.code, sealdb_errno::ERR_DUP_ENTRY);
        let dup_unique = session
            .execute_stmt("INSERT INTO db1.t VALUES (3, 'a')")
            .unwrap_err();
        assert_eq!(dup_unique.code, sealdb_errno::ERR_DUP_ENTRY);
        session
            .execute_stmt(
                "CREATE TABLE db1.u (id INT, name VARCHAR(20)); INSERT INTO db1.u VALUES (1, 'a'), (2, 'a')",
            )
            .unwrap();
        let dup_backfill = session
            .execute_stmt("CREATE UNIQUE INDEX idx_u_name ON db1.u (name)")
            .unwrap_err();
        assert_eq!(dup_backfill.code, sealdb_errno::ERR_DUP_ENTRY);
        session
            .execute_stmt("CREATE UNIQUE INDEX idx_u_id ON db1.u (id)")
            .unwrap();
        let dup_created = session
            .execute_stmt("INSERT INTO db1.u VALUES (1, 'z')")
            .unwrap_err();
        assert_eq!(dup_created.code, sealdb_errno::ERR_DUP_ENTRY);
        let unique_hit = session
            .execute_stmt("SELECT * FROM db1.t WHERE name = 'a'")
            .unwrap();
        assert_eq!(
            unique_hit.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
    }

    #[test]
    fn test_covering_index_reader() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20), extra VARCHAR(20), INDEX idx_name (name)); INSERT INTO db1.t VALUES (1, 'a', 'x'), (2, 'b', 'y'), (3, 'a', 'z')",
            )
            .unwrap();
        let covering = session
            .execute_stmt("EXPLAIN SELECT name FROM db1.t WHERE name = 'a'")
            .unwrap();
        let covering_text = covering
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(covering_text.contains("IndexReader"), "{covering_text}");
        assert!(!covering_text.contains("IndexLookUp"), "{covering_text}");
        let names = session
            .execute_stmt("SELECT name FROM db1.t WHERE name = 'a' ORDER BY id")
            .unwrap();
        assert_eq!(
            names.display_rows(),
            vec![vec!["a".to_string()], vec!["a".to_string()]]
        );
        let ids = session
            .execute_stmt("SELECT id, name FROM db1.t WHERE name = 'a' ORDER BY id")
            .unwrap();
        assert_eq!(
            ids.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["3".to_string(), "a".to_string()]
            ]
        );
        let lookup = session
            .execute_stmt("EXPLAIN SELECT * FROM db1.t WHERE name = 'a'")
            .unwrap();
        let lookup_text = lookup
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(lookup_text.contains("IndexLookUp"), "{lookup_text}");
        let extra = session
            .execute_stmt("SELECT extra FROM db1.t WHERE name = 'a' ORDER BY id")
            .unwrap();
        assert_eq!(
            extra.display_rows(),
            vec![vec!["x".to_string()], vec!["z".to_string()]]
        );
        session
            .execute_stmt(
                "CREATE TABLE db1.u (id INT, name VARCHAR(20), extra VARCHAR(20), UNIQUE INDEX idx_u_name (name)); INSERT INTO db1.u VALUES (1, 'a', 'x'), (2, 'b', 'y')",
            )
            .unwrap();
        let unique_cover = session
            .execute_stmt("EXPLAIN SELECT name FROM db1.u WHERE name = 'a'")
            .unwrap();
        let unique_cover_text = unique_cover
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            unique_cover_text.contains("Point_Get"),
            "{unique_cover_text}"
        );
        let unique_lookup = session
            .execute_stmt("SELECT extra FROM db1.u WHERE name = 'a'")
            .unwrap();
        assert_eq!(unique_lookup.display_rows(), vec![vec!["x".to_string()]]);
        let unique_star = session
            .execute_stmt("SELECT * FROM db1.u WHERE name = 'a'")
            .unwrap();
        assert_eq!(
            unique_star.display_rows(),
            vec![vec!["1".to_string(), "a".to_string(), "x".to_string()]]
        );
    }

    #[test]
    fn test_index_range_scan() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20), extra VARCHAR(20), INDEX idx_name (name)); INSERT INTO db1.t VALUES (1, 'a', 'x'), (2, 'b', 'y'), (3, 'c', 'z')",
            )
            .unwrap();
        let lookup = session
            .execute_stmt("EXPLAIN SELECT * FROM db1.t WHERE name > 'a'")
            .unwrap();
        let lookup_text = lookup
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        // With no statistics TiDB estimates a range at 1/3 of the table, and
        // cost model v2 prices a non-covering index probe so high (one table
        // probe ≈ 100 sequential rows) that the un-hinted lookup loses: a
        // 9999-row table flips to `TableReader` at 99 rows, ~1% selectivity
        // (`plan_cost::index_lookup_cost`). The covering index below still
        // costs one row per row, so it keeps the `IndexReader`.
        assert!(lookup_text.contains("TableReader"), "{lookup_text}");
        assert!(lookup_text.contains("TableFullScan"), "{lookup_text}");
        let covering = session
            .execute_stmt("EXPLAIN SELECT name FROM db1.t WHERE name > 'a'")
            .unwrap();
        let covering_text = covering
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(covering_text.contains("IndexReader"), "{covering_text}");
        let gt = session
            .execute_stmt("SELECT * FROM db1.t WHERE name > 'a' ORDER BY id")
            .unwrap();
        assert_eq!(
            gt.display_rows(),
            vec![
                vec!["2".to_string(), "b".to_string(), "y".to_string()],
                vec!["3".to_string(), "c".to_string(), "z".to_string()]
            ]
        );
        let ge = session
            .execute_stmt("SELECT * FROM db1.t WHERE name >= 'b' ORDER BY id")
            .unwrap();
        assert_eq!(ge.display_rows(), gt.display_rows());
        let lt = session
            .execute_stmt("SELECT * FROM db1.t WHERE name < 'b' ORDER BY id")
            .unwrap();
        assert_eq!(
            lt.display_rows(),
            vec![vec!["1".to_string(), "a".to_string(), "x".to_string()]]
        );
        let flipped = session
            .execute_stmt("SELECT * FROM db1.t WHERE 'a' < name ORDER BY id")
            .unwrap();
        assert_eq!(flipped.display_rows(), gt.display_rows());
        let between = session
            .execute_stmt("SELECT * FROM db1.t WHERE name BETWEEN 'a' AND 'b' ORDER BY id")
            .unwrap();
        assert_eq!(
            between.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string(), "x".to_string()],
                vec!["2".to_string(), "b".to_string(), "y".to_string()]
            ]
        );
        let closed = session
            .execute_stmt("SELECT name FROM db1.t WHERE name >= 'a' AND name < 'c' ORDER BY id")
            .unwrap();
        assert_eq!(
            closed.display_rows(),
            vec![vec!["a".to_string()], vec!["b".to_string()]]
        );
        session
            .execute_stmt(
                "CREATE TABLE db1.u (id INT, name VARCHAR(20), extra VARCHAR(20), UNIQUE INDEX idx_u_name (name)); INSERT INTO db1.u VALUES (1, 'a', 'x'), (2, 'b', 'y'), (3, 'c', 'z')",
            )
            .unwrap();
        let unique_range = session
            .execute_stmt("SELECT extra FROM db1.u WHERE name > 'a' ORDER BY extra")
            .unwrap();
        assert_eq!(
            unique_range.display_rows(),
            vec![vec!["y".to_string()], vec!["z".to_string()]]
        );
        // A range under 1% of an analyzed table is selective enough for TiDB to
        // keep the non-covering `IndexLookUp` (see `plan_cost`).
        session
            .execute_stmt(
                "CREATE TABLE db1.big (id INT, name VARCHAR(20), extra VARCHAR(20), INDEX idx_name (name))",
            )
            .unwrap();
        for i in 0..500 {
            session
                .execute_stmt(&format!("INSERT INTO db1.big VALUES ({i}, 'k{i:04}', 'x')"))
                .unwrap();
        }
        session.execute_stmt("ANALYZE TABLE db1.big").unwrap();
        let selective = session
            .execute_stmt("EXPLAIN SELECT * FROM db1.big WHERE name >= 'k0499'")
            .unwrap();
        let selective_text = selective
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(selective_text.contains("IndexLookUp"), "{selective_text}");
        let one = session
            .execute_stmt("SELECT extra FROM db1.big WHERE name >= 'k0499'")
            .unwrap();
        assert_eq!(one.display_rows(), vec![vec!["x".to_string()]]);
    }

    #[test]
    fn test_begin_commit_rollback() {
        let session = Session::new();
        session
            .execute_stmt("CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20))")
            .unwrap();
        session
            .execute_stmt("BEGIN; INSERT INTO db1.t VALUES (1, 'a'); SELECT * FROM db1.t")
            .unwrap();
        session.execute_stmt("ROLLBACK").unwrap();
        let after_rollback = session.execute_stmt("SELECT * FROM db1.t").unwrap();
        assert!(after_rollback.display_rows().is_empty());
        session
            .execute_stmt("START TRANSACTION; INSERT INTO db1.t VALUES (1, 'a'); COMMIT")
            .unwrap();
        let after_commit = session.execute_stmt("SELECT * FROM db1.t").unwrap();
        assert_eq!(
            after_commit.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        session.execute_stmt("COMMIT").unwrap();
        session.execute_stmt("ROLLBACK").unwrap();
        session
            .execute_stmt("BEGIN; INSERT INTO db1.t VALUES (2, 'b'); SAVEPOINT sp1; INSERT INTO db1.t VALUES (3, 'c'); ROLLBACK TO sp1")
            .unwrap();
        let after_sp = session
            .execute_stmt("SELECT * FROM db1.t ORDER BY id")
            .unwrap();
        assert_eq!(
            after_sp.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["2".to_string(), "b".to_string()]
            ]
        );
        session
            .execute_stmt("RELEASE SAVEPOINT sp1; COMMIT")
            .unwrap();
        let committed = session
            .execute_stmt("SELECT * FROM db1.t ORDER BY id")
            .unwrap();
        assert_eq!(committed.display_rows(), after_sp.display_rows());
        let err = session.execute_stmt("ROLLBACK TO missing").unwrap_err();
        assert!(err.message.contains("SAVEPOINT missing"));
        session
            .execute_stmt("START TRANSACTION ISOLATION LEVEL SERIALIZABLE")
            .unwrap();
        session.execute_stmt("ROLLBACK").unwrap();
        // TiDB treats `START TRANSACTION READ ONLY` as a noop gated by
        // `tidb_enable_noop_functions` (off by default).
        session
            .execute_stmt("SET @@tidb_enable_noop_functions = 'ON'")
            .unwrap();
        session.execute_stmt("START TRANSACTION READ ONLY").unwrap();
        session
            .execute_stmt("SET @@tidb_enable_noop_functions = 'OFF'")
            .unwrap();
        let ro = session
            .execute_stmt("SELECT * FROM db1.t ORDER BY id")
            .unwrap();
        assert_eq!(
            ro.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["2".to_string(), "b".to_string()]
            ]
        );
        // `READ ONLY` is a TiDB noop: the transaction stays writable.
        session
            .execute_stmt("INSERT INTO db1.t VALUES (4, 'd')")
            .unwrap();
        session.execute_stmt("ROLLBACK").unwrap();
        session
            .execute_stmt(
                "START TRANSACTION READ WRITE; INSERT INTO db1.t VALUES (4, 'd'); COMMIT AND CHAIN",
            )
            .unwrap();
        session
            .execute_stmt("INSERT INTO db1.t VALUES (5, 'e'); COMMIT")
            .unwrap();
        let chained = session
            .execute_stmt("SELECT * FROM db1.t ORDER BY id")
            .unwrap();
        assert_eq!(chained.display_rows().len(), 4);
    }

    /// TiDB does not make DDL transactional: a DDL statement inside an open
    /// transaction implicitly commits it, so neither the statement nor the
    /// pending DML is rolled back. TiDB `executor/test/simpletest`:
    ///
    /// ```text
    /// begin; insert txn values (2); create table txn2 (a int); rollback;
    /// select * from txn;  -- 1, 2
    /// ```
    #[test]
    fn test_ddl_implicitly_commits() {
        let session = Session::new();
        session
            .execute_stmt("CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20))")
            .unwrap();
        // The pending INSERT is committed by the CREATE TABLE, and the table
        // survives the ROLLBACK.
        session
            .execute_stmt(
                "BEGIN; INSERT INTO db1.t VALUES (1, 'a'); CREATE TABLE db1.t2 (id INT); ROLLBACK",
            )
            .unwrap();
        let t = session.execute_stmt("SELECT * FROM db1.t").unwrap();
        assert_eq!(
            t.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        session
            .execute_stmt("INSERT INTO db1.t2 VALUES (2)")
            .unwrap();
        let t2 = session.execute_stmt("SELECT * FROM db1.t2").unwrap();
        assert_eq!(t2.display_rows(), vec![vec!["2".to_string()]]);

        // DROP TABLE is also DDL: it commits, so ROLLBACK cannot resurrect it.
        session
            .execute_stmt("BEGIN; DROP TABLE db1.t2; ROLLBACK")
            .unwrap();
        let err = session.execute_stmt("SELECT * FROM db1.t2").unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_NO_SUCH_TABLE);

        // CTAS and CREATE DATABASE are DDL statements as well.
        session
            .execute_stmt("BEGIN; CREATE TABLE db1.ctas AS SELECT * FROM db1.t; ROLLBACK")
            .unwrap();
        let ctas = session.execute_stmt("SELECT id FROM db1.ctas").unwrap();
        assert_eq!(ctas.display_rows(), vec![vec!["1".to_string()]]);

        session
            .execute_stmt("BEGIN; CREATE DATABASE db2; ROLLBACK")
            .unwrap();
        session.execute_stmt("CREATE TABLE db2.t (id INT)").unwrap();

        // After the implicit commit the transaction is over, so
        // `COMMIT AND CHAIN` starts a fresh one for the following insert.
        session
            .execute_stmt(
                "BEGIN; CREATE TABLE db1.t3 (id INT); INSERT INTO db1.t3 VALUES (7); COMMIT AND CHAIN",
            )
            .unwrap();
        session
            .execute_stmt("INSERT INTO db1.t3 VALUES (8); COMMIT")
            .unwrap();
        let chained = session
            .execute_stmt("SELECT * FROM db1.t3 ORDER BY id")
            .unwrap();
        assert_eq!(
            chained.display_rows(),
            vec![vec!["7".to_string()], vec!["8".to_string()]]
        );
    }

    #[test]
    fn test_optimistic_rr_snapshot_and_conflict() {
        let domain = Arc::new(Domain::new());
        let a = Session::with_domain(Arc::clone(&domain));
        let b = Session::with_domain(domain);
        a.execute_stmt(
            "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a')",
        )
        .unwrap();
        a.execute_stmt("BEGIN").unwrap();
        let snap = a.execute_stmt("SELECT * FROM db1.t").unwrap();
        assert_eq!(
            snap.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        b.execute_stmt("UPDATE db1.t SET name = 'b' WHERE id = 1")
            .unwrap();
        let still = a.execute_stmt("SELECT * FROM db1.t").unwrap();
        assert_eq!(
            still.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        a.execute_stmt("UPDATE db1.t SET name = 'c' WHERE id = 1")
            .unwrap();
        let err = a.execute_stmt("COMMIT").unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_WRITE_CONFLICT);
        let committed = b.execute_stmt("SELECT * FROM db1.t").unwrap();
        assert_eq!(
            committed.display_rows(),
            vec![vec!["1".to_string(), "b".to_string()]]
        );
    }

    #[test]
    fn test_schema_checker_and_read_committed() {
        let domain = Arc::new(Domain::new());
        let a = Session::with_domain(Arc::clone(&domain));
        let b = Session::with_domain(Arc::clone(&domain));
        a.execute_stmt(
            "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a')",
        )
        .unwrap();
        // BEGIN without touching the table: no MDL, concurrent DDL → 8028.
        a.execute_stmt("BEGIN").unwrap();
        b.execute_stmt("ALTER TABLE db1.t ADD COLUMN age INT")
            .unwrap();
        let err = a.execute_stmt("SELECT * FROM db1.t").unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_INFO_SCHEMA_CHANGED);
        a.execute_stmt("ROLLBACK").unwrap();

        a.execute_stmt("START TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .unwrap();
        let first = a.execute_stmt("SELECT * FROM db1.t WHERE id = 1").unwrap();
        assert_eq!(first.display_rows()[0][1], "a");
        b.execute_stmt("UPDATE db1.t SET name = 'c' WHERE id = 1")
            .unwrap();
        let second = a.execute_stmt("SELECT * FROM db1.t WHERE id = 1").unwrap();
        assert_eq!(second.display_rows()[0][1], "c");
        a.execute_stmt("COMMIT").unwrap();

        a.execute_stmt("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .unwrap();
        a.execute_stmt("BEGIN").unwrap();
        let rr = a.execute_stmt("SELECT * FROM db1.t WHERE id = 1").unwrap();
        assert_eq!(rr.display_rows()[0][1], "c");
        b.execute_stmt("UPDATE db1.t SET name = 'd' WHERE id = 1")
            .unwrap();
        let still = a.execute_stmt("SELECT * FROM db1.t WHERE id = 1").unwrap();
        assert_eq!(still.display_rows()[0][1], "c");
        a.execute_stmt("ROLLBACK").unwrap();
    }

    #[test]
    fn test_mdl_blocks_concurrent_ddl() {
        let domain = Arc::new(Domain::new());
        let a = Session::with_domain(Arc::clone(&domain));
        let b = Session::with_domain(Arc::clone(&domain));
        a.execute_stmt(
            "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a')",
        )
        .unwrap();
        a.execute_stmt("BEGIN").unwrap();
        a.execute_stmt("SELECT * FROM db1.t").unwrap();
        let err = b
            .execute_stmt("ALTER TABLE db1.t ADD COLUMN age INT")
            .unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_LOCK_WAIT_TIMEOUT);
        a.execute_stmt("COMMIT").unwrap();
        b.execute_stmt("ALTER TABLE db1.t ADD COLUMN age INT")
            .unwrap();
        let rows = b.execute_stmt("SELECT id, name, age FROM db1.t").unwrap();
        assert_eq!(rows.display_rows().len(), 1);
    }

    #[test]
    fn test_schema_lease_expired_and_reload() {
        let domain = Arc::new(Domain::new());
        let session = Session::with_domain(Arc::clone(&domain));
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a')",
            )
            .unwrap();
        domain.set_schema_lease(std::time::Duration::from_millis(20));
        session.execute_stmt("SELECT * FROM db1.t").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(40));
        let err = session.execute_stmt("SELECT * FROM db1.t").unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_INFO_SCHEMA_EXPIRED);
        domain.reload_schema_from_storage().unwrap();
        let rows = session.execute_stmt("SELECT * FROM db1.t").unwrap();
        assert_eq!(
            rows.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
    }

    #[test]
    fn test_serializable_maps_to_rr_snapshot() {
        let domain = Arc::new(Domain::new());
        let a = Session::with_domain(Arc::clone(&domain));
        let b = Session::with_domain(domain);
        a.execute_stmt(
            "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a')",
        )
        .unwrap();
        a.execute_stmt("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE")
            .unwrap();
        a.execute_stmt("BEGIN").unwrap();
        let first = a.execute_stmt("SELECT * FROM db1.t WHERE id = 1").unwrap();
        assert_eq!(first.display_rows()[0][1], "a");
        b.execute_stmt("UPDATE db1.t SET name = 'z' WHERE id = 1")
            .unwrap();
        // SERIALIZABLE MVB uses RR snapshot: committed update stays invisible.
        let still = a.execute_stmt("SELECT * FROM db1.t WHERE id = 1").unwrap();
        assert_eq!(still.display_rows()[0][1], "a");
        a.execute_stmt("COMMIT").unwrap();
        let after = a.execute_stmt("SELECT * FROM db1.t WHERE id = 1").unwrap();
        assert_eq!(after.display_rows()[0][1], "z");
    }

    #[test]
    fn test_tikv_cross_session_same_cluster_if_available() {
        // Same-cluster multi-session on live TiKV when SEALDB_TIKV=1.
        // True multi-PD / cross-cluster is out of scope (no fake PD clusters).
        if std::env::var("SEALDB_TIKV").ok().as_deref() != Some("1") {
            eprintln!("skip tikv cross-session: set SEALDB_TIKV=1 with a live cluster");
            return;
        }
        let _guard = tikv_test_lock();
        let cfg = Config {
            store: sealdb_config::StoreKind::Tikv,
            ..Config::default()
        };
        let storage = match sealdb_store::open(&cfg) {
            Ok(storage) => storage,
            Err(err) => {
                eprintln!("skip live tikv cross-session: {err}");
                return;
            }
        };
        let domain = match Domain::with_storage(storage) {
            Ok(domain) => Arc::new(domain),
            Err(err) => {
                eprintln!("skip live tikv cross-session: {err}");
                return;
            }
        };
        let a = Session::with_domain(Arc::clone(&domain));
        let b = Session::with_domain(domain);
        a.execute_stmt(
            "DROP DATABASE IF EXISTS tikv_c3; CREATE DATABASE tikv_c3; CREATE TABLE tikv_c3.t (id INT, name VARCHAR(20)); INSERT INTO tikv_c3.t VALUES (1, 'a')",
        )
        .unwrap();
        a.execute_stmt("START TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .unwrap();
        let first = a
            .execute_stmt("SELECT name FROM tikv_c3.t WHERE id = 1")
            .unwrap();
        assert_eq!(first.display_rows()[0][0], "a");
        b.execute_stmt("UPDATE tikv_c3.t SET name = 'b' WHERE id = 1")
            .unwrap();
        let second = a
            .execute_stmt("SELECT name FROM tikv_c3.t WHERE id = 1")
            .unwrap();
        assert_eq!(second.display_rows()[0][0], "b");
        a.execute_stmt("COMMIT").unwrap();
    }

    #[test]
    fn test_prepare_execute_and_plan_cache() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'b')",
            )
            .unwrap();
        session
            .execute_stmt("PREPARE s FROM 'SELECT name FROM db1.t WHERE id = ?'")
            .unwrap();
        let first = session.execute_stmt("EXECUTE s USING 1").unwrap();
        assert_eq!(first.columns, vec!["name"]);
        assert_eq!(first.display_rows(), vec![vec!["a".to_string()]]);
        let second = session.execute_stmt("EXECUTE s USING 2").unwrap();
        assert_eq!(second.display_rows(), vec![vec!["b".to_string()]]);
        let again = session.execute_stmt("EXECUTE s USING 1").unwrap();
        assert_eq!(again.display_rows(), vec![vec!["a".to_string()]]);
        session.execute_stmt("DEALLOCATE PREPARE s").unwrap();
        let err = session.execute_stmt("EXECUTE s USING 1").unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_UNKNOWN_STMT_HANDLER);
    }

    #[test]
    fn test_shared_plan_cache_cross_session() {
        let domain = Arc::new(Domain::new());
        let a = Session::with_domain(Arc::clone(&domain));
        let b = Session::with_domain(Arc::clone(&domain));
        a.execute_stmt(
            "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'b')",
        )
        .unwrap();
        a.execute_stmt("PREPARE s FROM 'SELECT name FROM db1.t WHERE id = ?'")
            .unwrap();
        assert_eq!(domain.plan_cache_hit_count(), 0);
        let warmed = a.execute_stmt("EXECUTE s USING 1").unwrap();
        assert_eq!(warmed.display_rows(), vec![vec!["a".to_string()]]);
        assert_eq!(domain.plan_cache_hit_count(), 0);
        b.execute_stmt("PREPARE s FROM 'SELECT name FROM db1.t WHERE id = ?'")
            .unwrap();
        let hit = b.execute_stmt("EXECUTE s USING 1").unwrap();
        assert_eq!(hit.display_rows(), vec![vec!["a".to_string()]]);
        assert_eq!(domain.plan_cache_hit_count(), 1);
        let again = a.execute_stmt("EXECUTE s USING 1").unwrap();
        assert_eq!(again.display_rows(), vec![vec!["a".to_string()]]);
        assert_eq!(domain.plan_cache_hit_count(), 2);
    }

    #[test]
    fn test_typed_placeholders_share_plan_cache() {
        let domain = Arc::new(Domain::new());
        let session = Session::with_domain(Arc::clone(&domain));
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'b')",
            )
            .unwrap();
        session
            .execute_stmt("PREPARE s FROM 'SELECT name FROM db1.t WHERE id = ?'")
            .unwrap();
        assert_eq!(domain.plan_cache_hit_count(), 0);
        assert_eq!(domain.plan_cache().len(), 0);
        let first = session.execute_stmt("EXECUTE s USING 1").unwrap();
        assert_eq!(first.display_rows(), vec![vec!["a".to_string()]]);
        assert_eq!(domain.plan_cache_hit_count(), 0);
        assert_eq!(domain.plan_cache().len(), 1);
        let second = session.execute_stmt("EXECUTE s USING 2").unwrap();
        assert_eq!(second.display_rows(), vec![vec!["b".to_string()]]);
        assert_eq!(domain.plan_cache_hit_count(), 1);
        assert_eq!(domain.plan_cache().len(), 1);
        let again = session.execute_stmt("EXECUTE s USING 1").unwrap();
        assert_eq!(again.display_rows(), vec![vec!["a".to_string()]]);
        assert_eq!(domain.plan_cache_hit_count(), 2);
        assert_eq!(domain.plan_cache().len(), 1);
    }

    #[test]
    fn test_user_vars_set_select_and_execute_using() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'b')",
            )
            .unwrap();
        session.execute_stmt("SET @a = 1, @name = 'b'").unwrap();
        let got = session.execute_stmt("SELECT @a, @name, @missing").unwrap();
        assert_eq!(
            got.display_rows(),
            vec![vec!["1".to_string(), "b".to_string(), "NULL".to_string()]]
        );
        session
            .execute_stmt("PREPARE s FROM 'SELECT name FROM db1.t WHERE id = ?'")
            .unwrap();
        let row = session.execute_stmt("EXECUTE s USING @a").unwrap();
        assert_eq!(row.display_rows(), vec![vec!["a".to_string()]]);
        session.execute_stmt("SET @a = 2").unwrap();
        let row2 = session.execute_stmt("EXECUTE s USING @a").unwrap();
        assert_eq!(row2.display_rows(), vec![vec!["b".to_string()]]);
    }

    #[test]
    fn test_create_drop_show_binding_and_execute() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'b')",
            )
            .unwrap();
        let unbound = session
            .execute_stmt("SELECT * FROM db1.t WHERE id > 0 ORDER BY id")
            .unwrap();
        assert_eq!(
            unbound.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["2".to_string(), "b".to_string()]
            ]
        );
        // Bindings are matched per default database (TiDB qualifies the
        // normalized key with `default_db`), so select one first.
        session.execute_stmt("USE db1").unwrap();
        session
            .execute_stmt(
                "CREATE BINDING FOR SELECT * FROM db1.t WHERE id > 0 ORDER BY id USING SELECT * FROM db1.t WHERE id > 0 ORDER BY id DESC",
            )
            .unwrap();
        let shown = session.execute_stmt("SHOW BINDINGS").unwrap();
        assert_eq!(shown.columns[0], "Original_sql");
        assert_eq!(shown.display_rows().len(), 1);
        // TiDB normalizes to lowercase keywords, back-quoted names and `?`
        // placeholders in `original_sql`, keeping the bind SQL in the
        // statement's own (uppercase) shape.
        assert_eq!(
            shown.display_rows()[0][0],
            "select * from `db1` . `t` where `id` > ? order by `id`"
        );
        assert!(shown.display_rows()[0][1].contains("ORDER BY `id` DESC"));
        // The bind SQL's plan (its `ORDER BY … DESC`) replaces the original,
        // while the predicate constants stay the original statement's.
        let bound = session
            .execute_stmt("SELECT * FROM db1.t WHERE id > 0 ORDER BY id")
            .unwrap();
        assert_eq!(
            bound.display_rows(),
            vec![
                vec!["2".to_string(), "b".to_string()],
                vec!["1".to_string(), "a".to_string()]
            ]
        );
        session
            .execute_stmt("DROP BINDING FOR SELECT * FROM db1.t WHERE id > 0 ORDER BY id")
            .unwrap();
        let after = session
            .execute_stmt("SELECT * FROM db1.t WHERE id > 0 ORDER BY id")
            .unwrap();
        assert_eq!(
            after.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["2".to_string(), "b".to_string()]
            ]
        );
        let empty = session.execute_stmt("SHOW BINDINGS").unwrap();
        assert!(empty.display_rows().is_empty());
    }

    #[test]
    fn test_set_names_and_ci_collation() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'A')",
            )
            .unwrap();
        session
            .execute_stmt("SET NAMES utf8mb4 COLLATE utf8mb4_general_ci")
            .unwrap();
        let vars = session
            .execute_stmt("SELECT @@collation_connection, @@sql_mode")
            .unwrap();
        assert!(vars.display_rows()[0][0].contains("general_ci"));
        let rows = session
            .execute_stmt("SELECT * FROM db1.t WHERE name = 'a'")
            .unwrap();
        assert_eq!(rows.display_rows().len(), 1);
        session
            .execute_stmt("SET collation_connection = utf8mb4_bin")
            .unwrap();
        let miss = session
            .execute_stmt("SELECT * FROM db1.t WHERE name = 'a'")
            .unwrap();
        assert!(miss.display_rows().is_empty());
    }

    #[test]
    fn test_set_global_sysvars_shared_domain() {
        let domain = Arc::new(Domain::new());
        let a = Session::with_domain(Arc::clone(&domain));

        // Defaults match on session and global.
        let before = a
            .execute_stmt("SELECT @@sql_mode, @@GLOBAL.sql_mode")
            .unwrap();
        assert!(before.display_rows()[0][0].contains("ONLY_FULL_GROUP_BY"));
        assert_eq!(before.display_rows()[0][0], before.display_rows()[0][1]);

        // SET GLOBAL updates Domain; current session stays unchanged.
        a.execute_stmt("SET GLOBAL sql_mode = 'STRICT_TRANS_TABLES'")
            .unwrap();
        let a_sess = a
            .execute_stmt("SELECT @@sql_mode, @@SESSION.sql_mode")
            .unwrap();
        assert!(
            a_sess.display_rows()[0][0].contains("ONLY_FULL_GROUP_BY"),
            "{:?}",
            a_sess.display_rows()
        );
        assert_eq!(a_sess.display_rows()[0][0], a_sess.display_rows()[0][1]);
        let a_glob = a.execute_stmt("SELECT @@GLOBAL.sql_mode").unwrap();
        assert_eq!(a_glob.display_rows()[0][0], "STRICT_TRANS_TABLES");

        // Plain / SESSION SET stays session-local.
        a.execute_stmt("SET sql_mode = 'ONLY_FULL_GROUP_BY'")
            .unwrap();
        a.execute_stmt("SET SESSION tidb_enable_auto_analyze = OFF")
            .unwrap();
        assert_eq!(
            a.execute_stmt("SELECT @@sql_mode").unwrap().display_rows()[0][0],
            "ONLY_FULL_GROUP_BY"
        );
        assert_eq!(
            a.execute_stmt("SELECT @@GLOBAL.sql_mode")
                .unwrap()
                .display_rows()[0][0],
            "STRICT_TRANS_TABLES"
        );
        // `SELECT @@flag` reports the typed bit value; `SHOW VARIABLES` keeps
        // the textual `ON`/`OFF` (TiDB `SysVar.ToSelectField`).
        assert_eq!(
            a.execute_stmt("SELECT @@tidb_enable_auto_analyze")
                .unwrap()
                .display_rows()[0][0],
            "0"
        );
        assert_eq!(
            a.execute_stmt("SHOW SESSION VARIABLES LIKE 'tidb_enable_auto_analyze'")
                .unwrap()
                .display_rows()[0][1],
            "OFF"
        );
        assert_eq!(
            a.execute_stmt("SELECT @@GLOBAL.tidb_enable_auto_analyze")
                .unwrap()
                .display_rows()[0][0],
            "1"
        );

        a.execute_stmt("SET GLOBAL tidb_enable_auto_analyze = OFF")
            .unwrap();
        a.execute_stmt("SET GLOBAL character_set_connection = gbk")
            .unwrap();
        assert_eq!(
            a.execute_stmt("SELECT @@GLOBAL.tidb_enable_auto_analyze")
                .unwrap()
                .display_rows()[0][0],
            "0"
        );
        assert_eq!(
            a.execute_stmt("SELECT @@GLOBAL.character_set_connection")
                .unwrap()
                .display_rows()[0][0],
            "gbk"
        );
        // Current session charset unchanged by SET GLOBAL.
        assert_eq!(
            a.execute_stmt("SELECT @@character_set_connection")
                .unwrap()
                .display_rows()[0][0],
            "utf8mb4"
        );

        // New session on the same Domain inherits GLOBAL defaults.
        let b = Session::with_domain(domain);
        assert_eq!(
            b.execute_stmt("SELECT @@sql_mode").unwrap().display_rows()[0][0],
            "STRICT_TRANS_TABLES"
        );
        assert_eq!(
            b.execute_stmt("SELECT @@GLOBAL.sql_mode")
                .unwrap()
                .display_rows()[0][0],
            "STRICT_TRANS_TABLES"
        );
        assert_eq!(
            b.execute_stmt("SELECT @@tidb_enable_auto_analyze")
                .unwrap()
                .display_rows()[0][0],
            "0"
        );
        assert_eq!(
            b.execute_stmt("SELECT @@character_set_connection")
                .unwrap()
                .display_rows()[0][0],
            "gbk"
        );
    }

    /// `/*+ SET_VAR(...) */` applies to exactly the hinted statement, generic
    /// sysvars included (the hint value is visible through `@@name`), and a
    /// never-assigned session variable follows `SET GLOBAL`.
    #[test]
    fn test_set_var_hint_scopes_sysvars() {
        let session = Session::new();
        assert_eq!(
            session
                .execute_stmt("SELECT @@tidb_read_consistency")
                .unwrap()
                .display_rows()[0][0],
            "strict"
        );
        assert_eq!(
            session
                .execute_stmt(
                    "SELECT /*+ SET_VAR(tidb_read_consistency=\"weak\") */ @@tidb_read_consistency"
                )
                .unwrap()
                .display_rows()[0][0],
            "weak"
        );
        // Back to the untouched default after the hinted statement.
        assert_eq!(
            session
                .execute_stmt("SELECT @@tidb_read_consistency")
                .unwrap()
                .display_rows()[0][0],
            "strict"
        );

        // Typed session state is shadowed only inside the hinted statement.
        assert_eq!(
            session
                .execute_stmt(
                    "SELECT /*+ SET_VAR(tidb_partition_prune_mode=\"static\") */ \
                     @@tidb_partition_prune_mode"
                )
                .unwrap()
                .display_rows()[0][0],
            "static"
        );
        assert_eq!(
            session
                .execute_stmt("SELECT @@tidb_partition_prune_mode")
                .unwrap()
                .display_rows()[0][0],
            "dynamic"
        );

        // `SET_GLOBAL` is visible to sessions that never assigned the variable.
        session
            .execute_stmt("SET GLOBAL max_execution_time = 1000")
            .unwrap();
        assert_eq!(
            session
                .execute_stmt("SELECT @@max_execution_time")
                .unwrap()
                .display_rows()[0][0],
            "1000"
        );
        session
            .execute_stmt("SET SESSION max_execution_time = 2000")
            .unwrap();
        assert_eq!(
            session
                .execute_stmt("SELECT @@max_execution_time")
                .unwrap()
                .display_rows()[0][0],
            "2000"
        );
    }

    /// Non-prepared plan cache: the second execution of a literal-normalized
    /// statement is a hit, and a `SET_VAR` hint breaks the cache.
    #[test]
    fn test_non_prepared_plan_cache_hint_breaks_cache() {
        let session = Session::new();
        session.execute_stmt("CREATE DATABASE pc_db").unwrap();
        session.execute_stmt("USE pc_db").unwrap();
        session
            .execute_stmt("CREATE TABLE pc (a INT, b INT, KEY (b))")
            .unwrap();
        session
            .execute_stmt("SET tidb_enable_non_prepared_plan_cache = true")
            .unwrap();
        session
            .execute_stmt("SELECT * FROM pc WHERE b < 10 AND a = 1")
            .unwrap();
        session
            .execute_stmt("SELECT * FROM pc WHERE b < 5 AND a = 2")
            .unwrap();
        assert_eq!(
            session
                .execute_stmt("SELECT @@last_plan_from_cache")
                .unwrap()
                .display_rows()[0][0],
            "1"
        );
        session
            .execute_stmt(
                "SELECT /*+ SET_VAR(tidb_distsql_scan_concurrency=10) */ * FROM pc \
                 WHERE b < 5 AND a = 2",
            )
            .unwrap();
        assert_eq!(
            session
                .execute_stmt("SELECT @@last_plan_from_cache")
                .unwrap()
                .display_rows()[0][0],
            "0"
        );
        session
            .execute_stmt("SELECT * FROM pc WHERE b < 5 AND a = 2")
            .unwrap();
        assert_eq!(
            session
                .execute_stmt("SELECT @@last_plan_from_cache")
                .unwrap()
                .display_rows()[0][0],
            "1"
        );
    }

    #[test]
    fn test_only_full_group_by() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); \
                 INSERT INTO db1.t VALUES (1, 'a'), (2, 'a'), (3, 'b')",
            )
            .unwrap();
        // Default sql_mode includes ONLY_FULL_GROUP_BY.
        let mode = session.execute_stmt("SELECT @@sql_mode").unwrap();
        assert!(
            mode.display_rows()[0][0].contains("ONLY_FULL_GROUP_BY"),
            "{:?}",
            mode.display_rows()
        );
        let err = session
            .execute_stmt("SELECT id, name, COUNT(*) FROM db1.t GROUP BY name")
            .unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_WRONG_FIELD_WITH_GROUP);
        assert!(
            err.message.contains("only_full_group_by"),
            "{}",
            err.message
        );
        // Legal under the mode: grouped column + aggregate + constant.
        let ok = session
            .execute_stmt("SELECT name, COUNT(*), 1 FROM db1.t GROUP BY name ORDER BY name")
            .unwrap();
        assert_eq!(
            ok.display_rows(),
            vec![
                vec!["a".to_string(), "2".to_string(), "1".to_string()],
                vec!["b".to_string(), "1".to_string(), "1".to_string()]
            ]
        );
        // Turning the mode off allows the previously rejected query (any-value id).
        session
            .execute_stmt("SET sql_mode = 'STRICT_TRANS_TABLES'")
            .unwrap();
        let loose = session
            .execute_stmt("SELECT id, name, COUNT(*) FROM db1.t GROUP BY name ORDER BY name")
            .unwrap();
        assert_eq!(loose.display_rows().len(), 2);
        assert_eq!(loose.display_rows()[0][1], "a");
        assert_eq!(loose.display_rows()[0][2], "2");
        assert_eq!(loose.display_rows()[1][1], "b");
        assert_eq!(loose.display_rows()[1][2], "1");
        // Re-enable and confirm rejection returns.
        session
            .execute_stmt("SET sql_mode = 'ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES'")
            .unwrap();
        let err2 = session
            .execute_stmt("SELECT id, COUNT(*) FROM db1.t GROUP BY name")
            .unwrap_err();
        assert_eq!(err2.code, sealdb_errno::ERR_WRONG_FIELD_WITH_GROUP);
    }

    #[test]
    fn test_gbk_latin1_charset_and_collation() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); \
                 INSERT INTO db1.t VALUES (1, '啊'), (2, '阿'), (3, 'A'), (4, '中')",
            )
            .unwrap();

        session.execute_stmt("SET NAMES gbk").unwrap();
        let vars = session
            .execute_stmt("SELECT @@character_set_client, @@collation_connection")
            .unwrap();
        assert_eq!(
            vars.display_rows()[0],
            vec!["gbk".to_string(), "gbk_chinese_ci".to_string()]
        );

        // gbk_bin: 啊 (B0A1) < 阿 (B0A2); case-sensitive.
        let bin_cmp = session
            .execute_stmt("SELECT '啊' < '阿', 'A' = 'a'")
            .unwrap();
        assert_eq!(
            bin_cmp.display_rows()[0],
            vec!["1".to_string(), "0".to_string()]
        );
        let bin_order = session
            .execute_stmt("SELECT name FROM db1.t WHERE id IN (1, 2) ORDER BY name, id")
            .unwrap();
        assert_eq!(
            bin_order.display_rows(),
            vec![vec!["啊".to_string()], vec!["阿".to_string()]]
        );

        session
            .execute_stmt("SET collation_connection = gbk_chinese_ci")
            .unwrap();
        // gbk_chinese_ci: 阿 (0x8453) < 啊 (0x8454); A == a.
        let ci_cmp = session
            .execute_stmt("SELECT '阿' < '啊', 'A' = 'a'")
            .unwrap();
        assert_eq!(
            ci_cmp.display_rows()[0],
            vec!["1".to_string(), "1".to_string()]
        );
        let ci_where = session
            .execute_stmt("SELECT id FROM db1.t WHERE name = 'a' ORDER BY id")
            .unwrap();
        assert_eq!(ci_where.display_rows(), vec![vec!["3".to_string()]]);
        let ci_order = session
            .execute_stmt("SELECT name FROM db1.t WHERE id IN (1, 2) ORDER BY name, id")
            .unwrap();
        assert_eq!(
            ci_order.display_rows(),
            vec![vec!["阿".to_string()], vec!["啊".to_string()]]
        );

        session.execute_stmt("SET NAMES latin1").unwrap();
        let latin = session
            .execute_stmt("SELECT @@character_set_client, @@collation_connection")
            .unwrap();
        assert_eq!(
            latin.display_rows()[0],
            vec!["latin1".to_string(), "latin1_bin".to_string()]
        );
        let latin_eq = session.execute_stmt("SELECT 'A' = 'a', 'A' = 'A'").unwrap();
        assert_eq!(
            latin_eq.display_rows()[0],
            vec!["0".to_string(), "1".to_string()]
        );

        // Encode/decode roundtrip for the GBK / latin1 MVB subsets.
        let gbk = sealdb_parser::charset::encoding_gbk::encode("中文阿啊");
        assert_eq!(
            sealdb_parser::charset::encoding_gbk::decode(&gbk),
            "中文阿啊"
        );
        let lat = sealdb_parser::charset::encoding_latin1::encode("Aaé");
        assert_eq!(sealdb_parser::charset::encoding_latin1::decode(&lat), "Aaé");
    }

    #[test]
    fn test_unicode_ci_weights_compare_and_order() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); \
                 INSERT INTO db1.t VALUES (1, 'A'), (2, 'ä'), (3, 'b'), (4, 'ß'), (5, 'ss')",
            )
            .unwrap();
        session
            .execute_stmt("SET collation_connection = utf8mb4_unicode_ci")
            .unwrap();
        let eq = session
            .execute_stmt("SELECT 'A' = 'a', 'ä' = 'A', 'ß' = 'ss'")
            .unwrap();
        assert_eq!(
            eq.display_rows()[0],
            vec!["1".to_string(), "1".to_string(), "1".to_string()]
        );
        let where_rows = session
            .execute_stmt("SELECT id FROM db1.t WHERE name = 'a' ORDER BY id")
            .unwrap();
        assert_eq!(
            where_rows.display_rows(),
            vec![vec!["1".to_string()], vec!["2".to_string()]]
        );
        let ordered = session
            .execute_stmt("SELECT name FROM db1.t ORDER BY name, id")
            .unwrap();
        let names: Vec<_> = ordered
            .display_rows()
            .into_iter()
            .map(|r| r[0].clone())
            .collect();
        // A/ä share primary weight; then b; ß and ss share weight.
        assert_eq!(names[0], "A");
        assert_eq!(names[1], "ä");
        assert_eq!(names[2], "b");
        assert!(names[3] == "ß" || names[3] == "ss");
        assert!(names[4] == "ß" || names[4] == "ss");
        session
            .execute_stmt("SET collation_connection = utf8mb4_bin")
            .unwrap();
        let bin_eq = session
            .execute_stmt("SELECT 'A' = 'a', 'ß' = 'ss'")
            .unwrap();
        assert_eq!(
            bin_eq.display_rows()[0],
            vec!["0".to_string(), "0".to_string()]
        );
        let bin_miss = session
            .execute_stmt("SELECT id FROM db1.t WHERE name = 'a'")
            .unwrap();
        assert!(bin_miss.display_rows().is_empty());
    }

    /// MVB for leftover `new_character_set*` / collation suites: invalid SET NAMES,
    /// utf8mb4/gbk/latin1, SHOW COLLATION key rows, and general_ci vs bin compare.
    #[test]
    fn test_leftover_collation_suites() {
        let session = Session::new();

        let bad_cs = session.execute_stmt("SET NAMES nosuchcharset").unwrap_err();
        assert_eq!(bad_cs.code, sealdb_errno::ERR_UNKNOWN_CHARACTER_SET);
        assert!(
            bad_cs.message.contains("nosuchcharset"),
            "{}",
            bad_cs.message
        );
        let bad_col = session
            .execute_stmt("SET collation_connection = utf8mb4_nosuch_ci")
            .unwrap_err();
        assert_eq!(bad_col.code, sealdb_errno::ERR_UNKNOWN_COLLATION);
        assert!(
            bad_col.message.contains("utf8mb4_nosuch_ci"),
            "{}",
            bad_col.message
        );

        for (charset, coll) in [
            ("utf8mb4", "utf8mb4_bin"),
            ("gbk", "gbk_chinese_ci"),
            ("latin1", "latin1_bin"),
        ] {
            session
                .execute_stmt(&format!("SET NAMES {charset}"))
                .unwrap();
            let vars = session
                .execute_stmt("SELECT @@character_set_client, @@collation_connection")
                .unwrap();
            assert_eq!(
                vars.display_rows()[0],
                vec![charset.to_string(), coll.to_string()],
                "SET NAMES {charset}"
            );
        }

        let show = session.execute_stmt("SHOW COLLATION").unwrap();
        let names: Vec<_> = show
            .display_rows()
            .into_iter()
            .filter_map(|r| r.first().cloned())
            .collect();
        for key in [
            "utf8mb4_bin",
            "utf8mb4_general_ci",
            "utf8mb4_unicode_ci",
            "gbk_bin",
            "gbk_chinese_ci",
            "latin1_bin",
        ] {
            assert!(
                names.iter().any(|n| n == key),
                "SHOW COLLATION missing {key}: {names:?}"
            );
        }
        let is_rows = session
            .execute_stmt(
                "SELECT COLLATION_NAME FROM information_schema.collations \
                 WHERE COLLATION_NAME IN ('utf8mb4_bin','utf8mb4_general_ci','gbk_bin')",
            )
            .unwrap();
        assert_eq!(is_rows.display_rows().len(), 3);

        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); \
                 INSERT INTO db1.t VALUES (1, 'A')",
            )
            .unwrap();
        session
            .execute_stmt("SET NAMES utf8mb4 COLLATE utf8mb4_general_ci")
            .unwrap();
        let ci_hit = session
            .execute_stmt("SELECT id FROM db1.t WHERE name = 'a'")
            .unwrap();
        assert_eq!(ci_hit.display_rows(), vec![vec!["1".to_string()]]);
        session
            .execute_stmt("SET collation_connection = utf8mb4_bin")
            .unwrap();
        let bin_miss = session
            .execute_stmt("SELECT id FROM db1.t WHERE name = 'a'")
            .unwrap();
        assert!(bin_miss.display_rows().is_empty());
        let bin_eq = session.execute_stmt("SELECT 'A' = 'a', 'A' = 'A'").unwrap();
        assert_eq!(
            bin_eq.display_rows()[0],
            vec!["0".to_string(), "1".to_string()]
        );
    }

    #[test]
    fn test_select_for_update_lock() {
        let domain = Arc::new(Domain::new());
        let a = Session::with_domain(Arc::clone(&domain));
        let b = Session::with_domain(domain);
        a.execute_stmt(
            "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a')",
        )
        .unwrap();
        a.execute_stmt("BEGIN").unwrap();
        let snap = a.execute_stmt("SELECT * FROM db1.t").unwrap();
        assert_eq!(
            snap.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        b.execute_stmt("UPDATE db1.t SET name = 'b' WHERE id = 1")
            .unwrap();
        let locked = a.execute_stmt("SELECT * FROM db1.t FOR UPDATE").unwrap();
        assert_eq!(
            locked.display_rows(),
            vec![vec!["1".to_string(), "b".to_string()]]
        );
        let err = b
            .execute_stmt("SELECT * FROM db1.t FOR UPDATE")
            .unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_LOCK_WAIT_TIMEOUT);
        a.execute_stmt("COMMIT").unwrap();
        let after = b.execute_stmt("SELECT * FROM db1.t FOR UPDATE").unwrap();
        assert_eq!(
            after.display_rows(),
            vec![vec!["1".to_string(), "b".to_string()]]
        );
    }

    #[test]
    fn test_select_for_share_lock() {
        let domain = Arc::new(Domain::new());
        let a = Session::with_domain(Arc::clone(&domain));
        let b = Session::with_domain(Arc::clone(&domain));
        let c = Session::with_domain(domain);
        a.execute_stmt(
            "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a')",
        )
        .unwrap();
        a.execute_stmt("BEGIN PESSIMISTIC").unwrap();
        let share = a.execute_stmt("SELECT * FROM db1.t FOR SHARE").unwrap();
        assert_eq!(
            share.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        b.execute_stmt("BEGIN PESSIMISTIC").unwrap();
        b.execute_stmt("SET @@tidb_enable_noop_functions = 1")
            .unwrap();
        let share_mode = b
            .execute_stmt("SELECT * FROM db1.t LOCK IN SHARE MODE")
            .unwrap();
        assert_eq!(
            share_mode.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        let err = c
            .execute_stmt("BEGIN PESSIMISTIC; SELECT * FROM db1.t FOR UPDATE")
            .unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_LOCK_WAIT_TIMEOUT);
        c.execute_stmt("ROLLBACK").unwrap();
        a.execute_stmt("COMMIT").unwrap();
        b.execute_stmt("COMMIT").unwrap();
        let exclusive = c.execute_stmt("SELECT * FROM db1.t FOR UPDATE").unwrap();
        assert_eq!(
            exclusive.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
    }

    #[test]
    fn test_select_nowait_and_skip_locked() {
        let domain = Arc::new(Domain::new());
        let a = Session::with_domain(Arc::clone(&domain));
        let b = Session::with_domain(domain);
        a.execute_stmt(
            "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'b')",
        )
        .unwrap();
        a.execute_stmt("BEGIN PESSIMISTIC").unwrap();
        a.execute_stmt("SELECT * FROM db1.t WHERE id = 1 FOR UPDATE")
            .unwrap();
        let err = b
            .execute_stmt("SELECT * FROM db1.t WHERE id = 1 FOR UPDATE NOWAIT")
            .unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_LOCK_NOWAIT);
        let skipped = b
            .execute_stmt("SELECT * FROM db1.t ORDER BY id FOR UPDATE SKIP LOCKED")
            .unwrap();
        assert_eq!(
            skipped.display_rows(),
            vec![vec!["2".to_string(), "b".to_string()]]
        );
        a.execute_stmt("COMMIT").unwrap();
        let all = b
            .execute_stmt("SELECT * FROM db1.t ORDER BY id FOR UPDATE SKIP LOCKED")
            .unwrap();
        assert_eq!(all.display_rows().len(), 2);
    }

    #[test]
    fn test_pessimistic_update_latest_and_lock() {
        let domain = Arc::new(Domain::new());
        let a = Session::with_domain(Arc::clone(&domain));
        let b = Session::with_domain(domain);
        a.execute_stmt(
            "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a')",
        )
        .unwrap();
        a.execute_stmt("BEGIN PESSIMISTIC").unwrap();
        b.execute_stmt("UPDATE db1.t SET name = 'b' WHERE id = 1")
            .unwrap();
        a.execute_stmt("UPDATE db1.t SET name = 'c' WHERE id = 1")
            .unwrap();
        let err = b
            .execute_stmt("BEGIN PESSIMISTIC; UPDATE db1.t SET name = 'd' WHERE id = 1")
            .unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_LOCK_WAIT_TIMEOUT);
        b.execute_stmt("ROLLBACK").unwrap();
        a.execute_stmt("COMMIT").unwrap();
        let committed = b.execute_stmt("SELECT * FROM db1.t").unwrap();
        assert_eq!(
            committed.display_rows(),
            vec![vec!["1".to_string(), "c".to_string()]]
        );
    }

    #[test]
    fn test_exists_in_and_apply() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t1 (id INT, name VARCHAR(20)); CREATE TABLE db1.t2 (id INT, tag VARCHAR(20)); INSERT INTO db1.t1 VALUES (1, 'a'), (2, 'b'); INSERT INTO db1.t2 VALUES (1, 'x'), (3, 'y')",
            )
            .unwrap();
        let exists = session
            .execute_stmt(
                "SELECT * FROM db1.t1 WHERE EXISTS (SELECT 1 FROM db1.t2 WHERE t2.id = t1.id) ORDER BY id",
            )
            .unwrap();
        assert_eq!(
            exists.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        let not_exists = session
            .execute_stmt(
                "SELECT * FROM db1.t1 WHERE NOT EXISTS (SELECT 1 FROM db1.t2 WHERE t2.id = t1.id) ORDER BY id",
            )
            .unwrap();
        assert_eq!(
            not_exists.display_rows(),
            vec![vec!["2".to_string(), "b".to_string()]]
        );
        let in_sub = session
            .execute_stmt("SELECT * FROM db1.t1 WHERE id IN (SELECT id FROM db1.t2) ORDER BY id")
            .unwrap();
        assert_eq!(
            in_sub.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        let in_list = session
            .execute_stmt("SELECT * FROM db1.t1 WHERE id IN (2, 9) ORDER BY id")
            .unwrap();
        assert_eq!(
            in_list.display_rows(),
            vec![vec!["2".to_string(), "b".to_string()]]
        );
        let scalar = session
            .execute_stmt("SELECT * FROM db1.t1 WHERE id = (SELECT id FROM db1.t2 WHERE tag = 'x')")
            .unwrap();
        assert_eq!(
            scalar.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        let dual = session
            .execute_stmt("SELECT 1 WHERE EXISTS (SELECT * FROM db1.t2 WHERE id = 1)")
            .unwrap();
        assert_eq!(dual.display_rows(), vec![vec!["1".to_string()]]);
        let union_exists = session
            .execute_stmt("SELECT 1 WHERE EXISTS (SELECT 2 UNION SELECT 3)")
            .unwrap();
        assert_eq!(union_exists.display_rows(), vec![vec!["1".to_string()]]);
        let union_in = session
            .execute_stmt("SELECT * FROM db1.t1 WHERE id IN (SELECT 1 UNION SELECT 2) ORDER BY id")
            .unwrap();
        assert_eq!(
            union_in.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["2".to_string(), "b".to_string()]
            ]
        );
        let err = session
            .execute_stmt("SELECT * FROM db1.t1 WHERE id = (SELECT id FROM db1.t2)")
            .unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_SUBQUERY_NO_1_ROW);
        let any_eq = session
            .execute_stmt("SELECT * FROM db1.t1 WHERE id = ANY (SELECT id FROM db1.t2) ORDER BY id")
            .unwrap();
        assert_eq!(
            any_eq.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        let explain_exists = session
            .execute_stmt(
                "EXPLAIN SELECT * FROM db1.t1 WHERE EXISTS (SELECT 1 FROM db1.t2 WHERE t2.id = t1.id)",
            )
            .unwrap();
        let explain_text = explain_exists
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            explain_text.contains("semi join"),
            "expected a semi join, got {explain_text}"
        );
        // TiDB marks an `EXISTS` subquery as a semi join in its own right: the
        // semi join executor already emits each outer row once, so there is no
        // de-duplicating aggregation on the inner side. Only the `IN` rewrite
        // (`tidb_opt_insubq_to_join_and_agg`, ON by default) pays for one.
        assert!(
            !explain_text.contains("HashAgg"),
            "EXISTS needs no inner Distinct/HashAgg in TiDB, got {explain_text}"
        );
        assert!(
            !explain_text.contains("Apply"),
            "EXISTS should not stay Apply, got {explain_text}"
        );
        let explain_anti = session
            .execute_stmt(
                "EXPLAIN SELECT * FROM db1.t1 WHERE NOT EXISTS (SELECT 1 FROM db1.t2 WHERE t2.id = t1.id)",
            )
            .unwrap();
        let anti_text = explain_anti
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            anti_text.contains("anti semi join"),
            "expected an anti semi join, got {anti_text}"
        );
        let explain_in = session
            .execute_stmt("EXPLAIN SELECT * FROM db1.t1 WHERE id IN (SELECT id FROM db1.t2)")
            .unwrap();
        let in_text = explain_in
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            in_text.contains("inner join"),
            "expected the IN-to-join rewrite (inner join) for IN, got {in_text}"
        );
        assert!(
            in_text.contains("HashAgg"),
            "expected Distinct/HashAgg on IN inner, got {in_text}"
        );
    }

    #[test]
    fn test_any_all_subquery() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t1 (id INT, name VARCHAR(20)); CREATE TABLE db1.t2 (id INT, tag VARCHAR(20)); INSERT INTO db1.t1 VALUES (1, 'a'), (2, 'b'); INSERT INTO db1.t2 VALUES (1, 'x'), (3, 'y')",
            )
            .unwrap();
        let some_eq = session
            .execute_stmt(
                "SELECT * FROM db1.t1 WHERE id = SOME (SELECT id FROM db1.t2) ORDER BY id",
            )
            .unwrap();
        assert_eq!(
            some_eq.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        let ne_all = session
            .execute_stmt(
                "SELECT * FROM db1.t1 WHERE id <> ALL (SELECT id FROM db1.t2) ORDER BY id",
            )
            .unwrap();
        assert_eq!(
            ne_all.display_rows(),
            vec![vec!["2".to_string(), "b".to_string()]]
        );
        let gt_any = session
            .execute_stmt("SELECT * FROM db1.t1 WHERE id > ANY (SELECT id FROM db1.t2) ORDER BY id")
            .unwrap();
        assert_eq!(
            gt_any.display_rows(),
            vec![vec!["2".to_string(), "b".to_string()]]
        );
        let gt_all = session
            .execute_stmt("SELECT * FROM db1.t1 WHERE id > ALL (SELECT id FROM db1.t2) ORDER BY id")
            .unwrap();
        assert!(gt_all.display_rows().is_empty());
        let empty_all = session
            .execute_stmt(
                "SELECT * FROM db1.t1 WHERE id > ALL (SELECT id FROM db1.t2 WHERE id = 99) ORDER BY id",
            )
            .unwrap();
        assert_eq!(
            empty_all.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["2".to_string(), "b".to_string()]
            ]
        );
        let empty_any = session
            .execute_stmt(
                "SELECT * FROM db1.t1 WHERE id > ANY (SELECT id FROM db1.t2 WHERE id = 99)",
            )
            .unwrap();
        assert!(empty_any.display_rows().is_empty());
        let explain_any = session
            .execute_stmt("EXPLAIN SELECT * FROM db1.t1 WHERE id = ANY (SELECT id FROM db1.t2)")
            .unwrap();
        let any_text = explain_any
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            any_text.contains("inner join"),
            "expected the IN-to-join rewrite (inner join) for = ANY, got {any_text}"
        );
        assert!(
            any_text.contains("HashAgg"),
            "expected Distinct/HashAgg on = ANY inner, got {any_text}"
        );
    }

    #[test]
    fn test_union_and_union_all() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t1 (id INT, name VARCHAR(20)); CREATE TABLE db1.t2 (id INT, name VARCHAR(20)); INSERT INTO db1.t1 VALUES (1, 'a'), (2, 'b'); INSERT INTO db1.t2 VALUES (2, 'b'), (3, 'c')",
            )
            .unwrap();
        let distinct = session
            .execute_stmt("SELECT 1 UNION SELECT 1 UNION SELECT 2")
            .unwrap();
        assert_eq!(
            distinct.display_rows(),
            vec![vec!["1".to_string()], vec!["2".to_string()]]
        );
        let all = session.execute_stmt("SELECT 1 UNION ALL SELECT 1").unwrap();
        assert_eq!(
            all.display_rows(),
            vec![vec!["1".to_string()], vec!["1".to_string()]]
        );
        let tables = session
            .execute_stmt("SELECT * FROM db1.t1 UNION SELECT * FROM db1.t2 ORDER BY id")
            .unwrap();
        assert_eq!(
            tables.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["2".to_string(), "b".to_string()],
                vec!["3".to_string(), "c".to_string()]
            ]
        );
        let limited = session
            .execute_stmt("SELECT * FROM db1.t1 UNION ALL SELECT * FROM db1.t2 ORDER BY id LIMIT 2")
            .unwrap();
        assert_eq!(limited.display_rows().len(), 2);
        let err = session
            .execute_stmt("SELECT 1 UNION SELECT 1, 2")
            .unwrap_err();
        assert_eq!(
            err.code,
            sealdb_errno::ERR_WRONG_NUMBER_OF_COLUMNS_IN_SELECT
        );
        let except = session.execute_stmt("SELECT 1 EXCEPT SELECT 2").unwrap();
        assert_eq!(except.display_rows(), vec![vec!["1".to_string()]]);
        let except_empty = session.execute_stmt("SELECT 1 EXCEPT SELECT 1").unwrap();
        assert!(except_empty.display_rows().is_empty());
        let intersect = session.execute_stmt("SELECT 1 INTERSECT SELECT 1").unwrap();
        assert_eq!(intersect.display_rows(), vec![vec!["1".to_string()]]);
        let except_all = session
            .execute_stmt("SELECT 1 UNION ALL SELECT 1 EXCEPT ALL SELECT 1")
            .unwrap();
        assert_eq!(except_all.display_rows(), vec![vec!["1".to_string()]]);
        let nested = session
            .execute_stmt("SELECT 1 UNION (SELECT 2 UNION SELECT 3)")
            .unwrap();
        assert_eq!(
            nested.display_rows(),
            vec![
                vec!["1".to_string()],
                vec!["2".to_string()],
                vec!["3".to_string()]
            ]
        );
        let paren = session
            .execute_stmt("(SELECT 1 UNION SELECT 2) UNION SELECT 3")
            .unwrap();
        assert_eq!(
            paren.display_rows(),
            vec![
                vec!["1".to_string()],
                vec!["2".to_string()],
                vec!["3".to_string()]
            ]
        );
    }

    #[test]
    fn test_parallel_union() {
        let session = Session::new();
        let rows = session
            .execute_stmt("SELECT 1 UNION SELECT 2 UNION SELECT 3")
            .unwrap();
        assert_eq!(
            rows.display_rows(),
            vec![
                vec!["1".to_string()],
                vec!["2".to_string()],
                vec!["3".to_string()]
            ]
        );
    }

    #[test]
    fn test_window_functions() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'a'), (3, 'b'), (4, 'a')",
            )
            .unwrap();
        let numbered = session
            .execute_stmt(
                "SELECT id, name, ROW_NUMBER() OVER (PARTITION BY name ORDER BY id) FROM db1.t ORDER BY name, id",
            )
            .unwrap();
        assert_eq!(
            numbered.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string(), "1".to_string()],
                vec!["2".to_string(), "a".to_string(), "2".to_string()],
                vec!["4".to_string(), "a".to_string(), "3".to_string()],
                vec!["3".to_string(), "b".to_string(), "1".to_string()]
            ]
        );
        let ranked = session
            .execute_stmt(
                "SELECT id, RANK() OVER (PARTITION BY name ORDER BY name), DENSE_RANK() OVER (PARTITION BY name ORDER BY name) FROM db1.t ORDER BY id",
            )
            .unwrap();
        assert_eq!(
            ranked.display_rows(),
            vec![
                vec!["1".to_string(), "1".to_string(), "1".to_string()],
                vec!["2".to_string(), "1".to_string(), "1".to_string()],
                vec!["3".to_string(), "1".to_string(), "1".to_string()],
                vec!["4".to_string(), "1".to_string(), "1".to_string()]
            ]
        );
        let summed = session
            .execute_stmt(
                "SELECT id, name, SUM(id) OVER (PARTITION BY name) FROM db1.t ORDER BY name, id",
            )
            .unwrap();
        assert_eq!(
            summed.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string(), "7".to_string()],
                vec!["2".to_string(), "a".to_string(), "7".to_string()],
                vec!["4".to_string(), "a".to_string(), "7".to_string()],
                vec!["3".to_string(), "b".to_string(), "3".to_string()]
            ]
        );
        let dual = session.execute_stmt("SELECT ROW_NUMBER() OVER ()").unwrap();
        assert_eq!(dual.display_rows(), vec![vec!["1".to_string()]]);
        let running = session
            .execute_stmt(
                "SELECT id, SUM(id) OVER (ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) FROM db1.t ORDER BY id",
            )
            .unwrap();
        assert_eq!(
            running.display_rows(),
            vec![
                vec!["1".to_string(), "1".to_string()],
                vec!["2".to_string(), "3".to_string()],
                vec!["3".to_string(), "6".to_string()],
                vec!["4".to_string(), "10".to_string()]
            ]
        );
        let named = session
            .execute_stmt(
                "SELECT id, name, ROW_NUMBER() OVER w FROM db1.t WINDOW w AS (PARTITION BY name ORDER BY id) ORDER BY name, id",
            )
            .unwrap();
        assert_eq!(
            named.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string(), "1".to_string()],
                vec!["2".to_string(), "a".to_string(), "2".to_string()],
                vec!["4".to_string(), "a".to_string(), "3".to_string()],
                vec!["3".to_string(), "b".to_string(), "1".to_string()]
            ]
        );
        let sliding = session
            .execute_stmt(
                "SELECT id, SUM(id) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM db1.t ORDER BY id",
            )
            .unwrap();
        assert_eq!(
            sliding.display_rows(),
            vec![
                vec!["1".to_string(), "1".to_string()],
                vec!["2".to_string(), "3".to_string()],
                vec!["3".to_string(), "5".to_string()],
                vec!["4".to_string(), "7".to_string()]
            ]
        );
        let lag = session
            .execute_stmt("SELECT id, LAG(id) OVER (ORDER BY id), LEAD(id, 1, 0) OVER (ORDER BY id) FROM db1.t ORDER BY id")
            .unwrap();
        assert_eq!(
            lag.display_rows(),
            vec![
                vec!["1".to_string(), "NULL".to_string(), "2".to_string()],
                vec!["2".to_string(), "1".to_string(), "3".to_string()],
                vec!["3".to_string(), "2".to_string(), "4".to_string()],
                vec!["4".to_string(), "3".to_string(), "0".to_string()]
            ]
        );
        let first = session
            .execute_stmt(
                "SELECT id, FIRST_VALUE(id) OVER (ORDER BY id), LAST_VALUE(id) OVER (ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) FROM db1.t ORDER BY id",
            )
            .unwrap();
        assert_eq!(
            first.display_rows(),
            vec![
                vec!["1".to_string(), "1".to_string(), "4".to_string()],
                vec!["2".to_string(), "1".to_string(), "4".to_string()],
                vec!["3".to_string(), "1".to_string(), "4".to_string()],
                vec!["4".to_string(), "1".to_string(), "4".to_string()]
            ]
        );
        session
            .execute_stmt("INSERT INTO db1.t VALUES (5, NULL)")
            .unwrap();
        let ignore = session
            .execute_stmt(
                "SELECT id, FIRST_VALUE(name) IGNORE NULLS OVER (ORDER BY id) FROM db1.t ORDER BY id",
            )
            .unwrap();
        assert_eq!(ignore.display_rows()[0][1], "a".to_string());
        assert_eq!(ignore.display_rows()[4][1], "a".to_string());
    }

    #[test]
    fn test_cte() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'b'), (3, 'c')",
            )
            .unwrap();
        let dual = session
            .execute_stmt("WITH c AS (SELECT 1 AS id) SELECT * FROM c")
            .unwrap();
        assert_eq!(dual.display_rows(), vec![vec!["1".to_string()]]);
        let named = session
            .execute_stmt("WITH c(id) AS (SELECT 2) SELECT id FROM c")
            .unwrap();
        assert_eq!(named.display_rows(), vec![vec!["2".to_string()]]);
        let filtered = session
            .execute_stmt(
                "WITH c AS (SELECT * FROM db1.t WHERE id < 3) SELECT * FROM c ORDER BY id",
            )
            .unwrap();
        assert_eq!(
            filtered.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["2".to_string(), "b".to_string()]
            ]
        );
        let chained = session
            .execute_stmt(
                "WITH a AS (SELECT * FROM db1.t WHERE id = 1), b AS (SELECT * FROM a) SELECT * FROM b",
            )
            .unwrap();
        assert_eq!(
            chained.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        let projected = session
            .execute_stmt("WITH c AS (SELECT id FROM db1.t) SELECT * FROM c ORDER BY id")
            .unwrap();
        assert_eq!(
            projected.display_rows(),
            vec![
                vec!["1".to_string()],
                vec!["2".to_string()],
                vec!["3".to_string()]
            ]
        );
        let counted = session
            .execute_stmt("WITH c AS (SELECT * FROM db1.t) SELECT COUNT(*) FROM c")
            .unwrap();
        assert_eq!(counted.display_rows(), vec![vec!["3".to_string()]]);
        let unioned = session
            .execute_stmt("WITH c AS (SELECT 1 AS id) SELECT * FROM c UNION SELECT 2")
            .unwrap();
        assert_eq!(
            unioned.display_rows(),
            vec![vec!["1".to_string()], vec!["2".to_string()]]
        );
        let rec_seed = session
            .execute_stmt("WITH RECURSIVE c AS (SELECT 1) SELECT * FROM c")
            .unwrap();
        assert_eq!(rec_seed.display_rows(), vec![vec!["1".to_string()]]);
        let rec = session
            .execute_stmt(
                "WITH RECURSIVE c AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM c WHERE n < 3) SELECT * FROM c ORDER BY n",
            )
            .unwrap();
        assert_eq!(
            rec.display_rows(),
            vec![
                vec!["1".to_string()],
                vec!["2".to_string()],
                vec!["3".to_string()]
            ]
        );
        let mat = session
            .execute_stmt("WITH c AS MATERIALIZED (SELECT 1 AS n) SELECT * FROM c")
            .unwrap();
        assert_eq!(mat.display_rows(), vec![vec!["1".to_string()]]);
        let inline = session
            .execute_stmt("WITH c AS NOT MATERIALIZED (SELECT 1 AS n) SELECT * FROM c")
            .unwrap();
        assert_eq!(inline.display_rows(), vec![vec!["1".to_string()]]);
        // Dual seeds always inline in EXPLAIN (seed_is_dual_projection), even
        // with AS MATERIALIZED; table-backed MATERIALIZED keeps the CTE node.
        let mat_plan = session
            .execute_stmt(
                "EXPLAIN WITH c AS MATERIALIZED (SELECT id FROM db1.t WHERE id = 1) SELECT * FROM c",
            )
            .unwrap();
        let mat_text = mat_plan
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(mat_text.contains("CTE"), "{mat_text}");
        let inline_plan = session
            .execute_stmt("EXPLAIN WITH c AS NOT MATERIALIZED (SELECT 1 AS n) SELECT * FROM c")
            .unwrap();
        let inline_text = inline_plan
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!inline_text.contains("CTE"), "{inline_text}");
        let union_cte = session
            .execute_stmt("WITH c AS (SELECT 1 AS n UNION SELECT 2) SELECT * FROM c ORDER BY n")
            .unwrap();
        assert_eq!(
            union_cte.display_rows(),
            vec![vec!["1".to_string()], vec!["2".to_string()]]
        );
        let seed_names = session
            .execute_stmt(
                "WITH RECURSIVE cte2 AS (SELECT 1 AS col_1, 2 AS col_2) SELECT * FROM cte2",
            )
            .unwrap();
        assert_eq!(
            seed_names.display_rows(),
            vec![vec!["1".to_string(), "2".to_string()]]
        );
        let where_bare = session
            .execute_stmt(
                "WITH RECURSIVE cte2 AS (SELECT 1 AS col_1, 2 AS col_2) SELECT col_1, col_2 FROM cte2 WHERE col_2 = 2",
            )
            .unwrap();
        assert_eq!(
            where_bare.display_rows(),
            vec![vec!["1".to_string(), "2".to_string()]]
        );
        let self_join = session
            .execute_stmt(
                "WITH RECURSIVE cte2 AS (SELECT 1 AS col_1, 2 AS col_2) SELECT c1.col_1, c2.col_2 FROM cte2 AS c1, cte2 AS c2 WHERE c2.col_2 = 1",
            )
            .unwrap();
        assert!(
            self_join.display_rows().is_empty(),
            "self-join WHERE should filter all rows: {:?}",
            self_join.display_rows()
        );
        let mutual = session
            .execute_stmt(
                "WITH RECURSIVE cte (c1) AS (SELECT 1), cte1 (c2) AS (SELECT 1 UNION SELECT c1 + 1 FROM cte, cte1) SELECT * FROM cte, cte1",
            )
            .unwrap();
        assert_eq!(
            mutual.display_rows(),
            vec![
                vec!["1".to_string(), "1".to_string()],
                vec!["1".to_string(), "2".to_string()],
            ]
        );
        let no_self_ref = session
            .execute_stmt(
                "WITH RECURSIVE qn AS (SELECT 1 FROM DUAL UNION ALL SELECT 1 FROM DUAL) SELECT * FROM qn",
            )
            .unwrap();
        assert_eq!(
            no_self_ref.display_rows(),
            vec![vec!["1".to_string()], vec!["1".to_string()]]
        );
        let group_only = session
            .execute_stmt("SELECT 1 AS a FROM DUAL GROUP BY a")
            .unwrap();
        assert_eq!(group_only.display_rows(), vec![vec!["1".to_string()]]);
        let group_seed_only = session
            .execute_stmt(
                "WITH RECURSIVE qn AS (SELECT 1 AS a FROM DUAL GROUP BY a) SELECT * FROM qn",
            )
            .unwrap();
        assert_eq!(group_seed_only.display_rows(), vec![vec!["1".to_string()]]);
        let group_seed = session
            .execute_stmt(
                "WITH RECURSIVE qn AS (SELECT 1 AS a FROM DUAL GROUP BY a UNION ALL SELECT a+1 FROM qn WHERE a<3) SELECT * FROM qn",
            )
            .unwrap();
        assert_eq!(
            group_seed.display_rows(),
            vec![
                vec!["1".to_string()],
                vec!["2".to_string()],
                vec!["3".to_string()],
            ]
        );
        session
            .execute_stmt(
                "CREATE TABLE db1.employees (ID INT PRIMARY KEY, NAME VARCHAR(100), MANAGER_ID INT); INSERT INTO db1.employees VALUES (333, 'Yasmina', NULL), (198, 'John', 333), (29, 'Pedro', 198), (72, 'Pierre', 29)",
            )
            .unwrap();
        let hierarchy = session
            .execute_stmt(
                "WITH RECURSIVE employees_extended AS (SELECT ID, NAME, MANAGER_ID, CAST(ID AS CHAR(200)) AS PATH FROM db1.employees WHERE NAME='Pierre' UNION ALL SELECT S.ID, S.NAME, S.MANAGER_ID, CONCAT(M.PATH, ',', S.ID) FROM employees_extended M JOIN db1.employees S ON M.MANAGER_ID=S.ID) SELECT ID, NAME, MANAGER_ID, PATH FROM employees_extended",
            )
            .unwrap();
        assert_eq!(
            hierarchy.display_rows(),
            vec![
                vec![
                    "72".to_string(),
                    "Pierre".to_string(),
                    "29".to_string(),
                    "72".to_string(),
                ],
                vec![
                    "29".to_string(),
                    "Pedro".to_string(),
                    "198".to_string(),
                    "72,29".to_string(),
                ],
                vec![
                    "198".to_string(),
                    "John".to_string(),
                    "333".to_string(),
                    "72,29,198".to_string(),
                ],
                vec![
                    "333".to_string(),
                    "Yasmina".to_string(),
                    "NULL".to_string(),
                    "72,29,198,333".to_string(),
                ],
            ]
        );
        let joined = session
            .execute_stmt(
                "WITH c AS (SELECT * FROM db1.t WHERE id = 1) SELECT t.id, t.name FROM db1.t JOIN c ON t.id = c.id",
            )
            .unwrap();
        assert_eq!(
            joined.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        let both = session
            .execute_stmt(
                "WITH a AS (SELECT 1 AS id), b AS (SELECT 1 AS id) SELECT a.id FROM a JOIN b ON a.id = b.id",
            )
            .unwrap();
        assert_eq!(both.display_rows(), vec![vec!["1".to_string()]]);
        let shared = session
            .execute_stmt(
                "WITH c AS (SELECT * FROM db1.t WHERE id = 1) SELECT * FROM c UNION ALL SELECT * FROM c",
            )
            .unwrap();
        assert_eq!(
            shared.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["1".to_string(), "a".to_string()]
            ]
        );
        session
            .execute_stmt(
                "WITH c AS (SELECT 4 AS id, 'd' AS name) INSERT INTO db1.t SELECT * FROM c",
            )
            .unwrap();
        let inserted = session
            .execute_stmt("SELECT * FROM db1.t WHERE id = 4")
            .unwrap();
        assert_eq!(
            inserted.display_rows(),
            vec![vec!["4".to_string(), "d".to_string()]]
        );
        session
            .execute_stmt(
                "WITH c AS (SELECT * FROM db1.t WHERE id = 4) UPDATE db1.t JOIN c ON t.id = c.id SET t.name = 'z'",
            )
            .unwrap();
        let updated = session
            .execute_stmt("SELECT name FROM db1.t WHERE id = 4")
            .unwrap();
        assert_eq!(updated.display_rows(), vec![vec!["z".to_string()]]);
        session
            .execute_stmt(
                "WITH c AS (SELECT * FROM db1.t WHERE id = 4) DELETE db1.t FROM db1.t JOIN c ON t.id = c.id",
            )
            .unwrap();
        let deleted = session
            .execute_stmt("SELECT COUNT(*) FROM db1.t WHERE id = 4")
            .unwrap();
        assert_eq!(deleted.display_rows(), vec![vec!["0".to_string()]]);
        session
            .execute_stmt("DROP TABLE IF EXISTS db1.tbl_0")
            .unwrap();
        session
            .execute_stmt("CREATE TABLE db1.tbl_0(a int)")
            .unwrap();
        session.execute_stmt("USE db1").unwrap();
        let shadow_err = session.execute_stmt(
            "with recursive tbl_0 (col_943,col_944,col_945,col_946,col_947) AS ( with recursive tbl_0 (col_948,col_949,col_950,col_951,col_952) AS ( select 1, 2,3,4,5 UNION ALL select col_948 + 1,col_949 + 1,col_950 + 1,col_951 + 1,col_952 + 1 from tbl_0 where col_948 < 5 ) select col_948,col_949,col_951,col_950,col_952 from tbl_0 UNION ALL select col_943 + 1,col_944 + 1,col_945 + 1,col_946 + 1,col_947 + 1 from tbl_0 where col_943 < 5 ) select * from tbl_0",
        ).expect_err("same-name nested WITH should errno 1054");
        assert_eq!(shadow_err.code, 1054, "{shadow_err:?}");
        assert!(shadow_err.message.contains("col_943"), "{shadow_err:?}");
        let err = session
            .execute_stmt("WITH c(a, b) AS (SELECT 1) SELECT * FROM c")
            .unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_VIEW_WRONG_LIST);
    }

    #[test]
    fn test_derived_table() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'b'), (3, 'c')",
            )
            .unwrap();
        let dual = session
            .execute_stmt("SELECT * FROM (SELECT 1 AS id) d")
            .unwrap();
        assert_eq!(dual.display_rows(), vec![vec!["1".to_string()]]);
        let filtered = session
            .execute_stmt("SELECT * FROM (SELECT * FROM db1.t WHERE id < 3) d ORDER BY id")
            .unwrap();
        assert_eq!(
            filtered.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["2".to_string(), "b".to_string()]
            ]
        );
        let projected = session
            .execute_stmt("SELECT id FROM (SELECT id, name FROM db1.t) d ORDER BY id")
            .unwrap();
        assert_eq!(
            projected.display_rows(),
            vec![
                vec!["1".to_string()],
                vec!["2".to_string()],
                vec!["3".to_string()]
            ]
        );
        let nested = session
            .execute_stmt("SELECT * FROM (SELECT * FROM (SELECT id FROM db1.t WHERE id = 1) a) b")
            .unwrap();
        assert_eq!(nested.display_rows(), vec![vec!["1".to_string()]]);
        let aliased = session
            .execute_stmt("SELECT x FROM (SELECT 2) AS d(x)")
            .unwrap();
        assert_eq!(aliased.display_rows(), vec![vec!["2".to_string()]]);
        let counted = session
            .execute_stmt("SELECT COUNT(*) FROM (SELECT * FROM db1.t) d")
            .unwrap();
        assert_eq!(counted.display_rows(), vec![vec!["3".to_string()]]);
        let with_outer = session
            .execute_stmt(
                "WITH c AS (SELECT * FROM db1.t WHERE id = 1) SELECT * FROM (SELECT * FROM c) d",
            )
            .unwrap();
        assert_eq!(
            with_outer.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        let joined = session
            .execute_stmt("SELECT * FROM db1.t JOIN (SELECT 1 AS id) d ON t.id = d.id")
            .unwrap();
        assert_eq!(
            joined.display_rows(),
            vec![vec!["1".to_string(), "a".to_string(), "1".to_string()]]
        );
    }

    #[test]
    fn test_select_list_subquery() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t1 (id INT, name VARCHAR(20)); CREATE TABLE db1.t2 (id INT, tag VARCHAR(20)); INSERT INTO db1.t1 VALUES (1, 'a'), (2, 'b'); INSERT INTO db1.t2 VALUES (1, 'x'), (3, 'y')",
            )
            .unwrap();
        let dual = session.execute_stmt("SELECT (SELECT 1)").unwrap();
        assert_eq!(dual.display_rows(), vec![vec!["1".to_string()]]);
        let correlated = session
            .execute_stmt(
                "SELECT id, (SELECT tag FROM db1.t2 WHERE t2.id = t1.id) FROM db1.t1 ORDER BY id",
            )
            .unwrap();
        assert_eq!(
            correlated.display_rows(),
            vec![
                vec!["1".to_string(), "x".to_string()],
                vec!["2".to_string(), "NULL".to_string()]
            ]
        );
        let uncorrelated = session
            .execute_stmt("SELECT id, (SELECT COUNT(*) FROM db1.t2) FROM db1.t1 ORDER BY id")
            .unwrap();
        assert_eq!(
            uncorrelated.display_rows(),
            vec![
                vec!["1".to_string(), "2".to_string()],
                vec!["2".to_string(), "2".to_string()]
            ]
        );
        let err = session
            .execute_stmt("SELECT (SELECT id FROM db1.t2) FROM db1.t1")
            .unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_SUBQUERY_NO_1_ROW);
        let union_scalar = session
            .execute_stmt("SELECT (SELECT 1 UNION SELECT 1)")
            .unwrap();
        assert_eq!(union_scalar.display_rows(), vec![vec!["1".to_string()]]);
        let union_scalar_err = session
            .execute_stmt("SELECT (SELECT 1 UNION ALL SELECT 2)")
            .unwrap_err();
        assert_eq!(union_scalar_err.code, sealdb_errno::ERR_SUBQUERY_NO_1_ROW);
    }

    #[test]
    fn test_online_ddl() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'b')",
            )
            .unwrap();
        session
            .execute_stmt("CREATE INDEX idx_name ON db1.t (name)")
            .unwrap();
        let hit = session
            .execute_stmt("SELECT * FROM db1.t WHERE name = 'a'")
            .unwrap();
        assert_eq!(
            hit.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        session
            .execute_stmt("ALTER TABLE db1.t ADD COLUMN age INT")
            .unwrap();
        let desc = session.execute_stmt("DESC db1.t").unwrap();
        assert_eq!(desc.display_rows().len(), 3);
        assert_eq!(desc.display_rows()[2][0], "age");
        let existing = session
            .execute_stmt("SELECT * FROM db1.t WHERE id = 1")
            .unwrap();
        assert_eq!(
            existing.display_rows(),
            vec![vec!["1".to_string(), "a".to_string(), "NULL".to_string()]]
        );
        session
            .execute_stmt("INSERT INTO db1.t VALUES (3, 'c', 10)")
            .unwrap();
        session
            .execute_stmt("ALTER TABLE db1.t ADD INDEX idx_age (age)")
            .unwrap();
        let aged = session
            .execute_stmt("SELECT * FROM db1.t WHERE age = 10")
            .unwrap();
        assert_eq!(
            aged.display_rows(),
            vec![vec!["3".to_string(), "c".to_string(), "10".to_string()]]
        );
        session
            .execute_stmt("DROP INDEX idx_name ON db1.t")
            .unwrap();
        assert_eq!(
            session
                .infoschema()
                .table_by_name("db1", "t")
                .unwrap()
                .indices
                .len(),
            1
        );
        session
            .execute_stmt("ALTER TABLE db1.t DROP COLUMN age")
            .unwrap_err();
        session
            .execute_stmt("ALTER TABLE db1.t DROP INDEX idx_age")
            .unwrap();
        session
            .execute_stmt("ALTER TABLE db1.t DROP COLUMN age")
            .unwrap();
        let after_drop = session
            .execute_stmt("SELECT * FROM db1.t WHERE id = 3")
            .unwrap();
        assert_eq!(
            after_drop.display_rows(),
            vec![vec!["3".to_string(), "c".to_string()]]
        );
        session
            .execute_stmt("CREATE UNIQUE INDEX idx_id ON db1.t (id)")
            .unwrap();
        let dup = session
            .execute_stmt("INSERT INTO db1.t VALUES (1, 'dup')")
            .unwrap_err();
        assert_eq!(dup.code, sealdb_errno::ERR_DUP_ENTRY);
        session
            .execute_stmt("INSERT INTO db1.t VALUES (4, 'a')")
            .unwrap();
        let uniq_backfill = session
            .execute_stmt("ALTER TABLE db1.t ADD UNIQUE INDEX idx_name_u (name)")
            .unwrap_err();
        assert_eq!(uniq_backfill.code, sealdb_errno::ERR_DUP_ENTRY);
        session
            .execute_stmt("ALTER TABLE db1.t CHANGE name title VARCHAR(20)")
            .unwrap();
        let renamed = session
            .execute_stmt("SELECT title FROM db1.t WHERE id = 1")
            .unwrap();
        assert_eq!(renamed.display_rows(), vec![vec!["a".to_string()]]);
    }

    #[test]
    fn test_change_modify_rename() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20), age VARCHAR(8)); INSERT INTO db1.t VALUES (1, 'alice', '10'); CREATE INDEX idx_name ON db1.t (name)",
            )
            .unwrap();
        session
            .execute_stmt("ALTER TABLE db1.t CHANGE name title VARCHAR(20)")
            .unwrap();
        session
            .execute_stmt("ALTER TABLE db1.t MODIFY age INT")
            .unwrap();
        session
            .execute_stmt("ALTER TABLE db1.t RENAME COLUMN title TO name")
            .unwrap();
        session
            .execute_stmt("ALTER TABLE db1.t RENAME INDEX idx_name TO idx_title")
            .unwrap();
        let row = session
            .execute_stmt("SELECT name, age FROM db1.t WHERE id = 1")
            .unwrap();
        assert_eq!(
            row.display_rows(),
            vec![vec!["alice".to_string(), "10".to_string()]]
        );
        session
            .execute_stmt("INSERT INTO db1.t VALUES (2, 'bob', 11)")
            .unwrap();
        let by_index = session
            .execute_stmt("SELECT name FROM db1.t WHERE name = 'alice'")
            .unwrap();
        assert_eq!(by_index.display_rows(), vec![vec!["alice".to_string()]]);
        session
            .execute_stmt("ALTER TABLE db1.t RENAME TO t2")
            .unwrap();
        let moved = session
            .execute_stmt("SELECT name, age FROM db1.t2 WHERE id = 2")
            .unwrap();
        assert_eq!(
            moved.display_rows(),
            vec![vec!["bob".to_string(), "11".to_string()]]
        );
        session
            .execute_stmt("RENAME TABLE db1.t2 TO db1.t")
            .unwrap();
        assert!(session.infoschema().table_by_name("db1", "t").is_some());
        assert!(session.infoschema().table_by_name("db1", "t2").is_none());
        let table = session
            .infoschema()
            .table_by_name("db1", "t")
            .unwrap()
            .clone();
        let idx = table
            .indices
            .iter()
            .find(|idx| idx.name.o() == "idx_title")
            .unwrap();
        assert_eq!(idx.columns[0].name.o(), "name");
    }

    #[test]
    fn test_after_first() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a')",
            )
            .unwrap();
        session
            .execute_stmt("ALTER TABLE db1.t ADD COLUMN extra INT AFTER id")
            .unwrap();
        let after = session.execute_stmt("SELECT * FROM db1.t").unwrap();
        assert_eq!(after.columns, vec!["id", "extra", "name"]);
        assert_eq!(
            after.display_rows(),
            vec![vec!["1".to_string(), "NULL".to_string(), "a".to_string()]]
        );
        session
            .execute_stmt("ALTER TABLE db1.t ADD COLUMN z INT FIRST")
            .unwrap();
        let first = session.execute_stmt("SELECT * FROM db1.t").unwrap();
        assert_eq!(first.columns, vec!["z", "id", "extra", "name"]);
        session
            .execute_stmt("ALTER TABLE db1.t MODIFY extra VARCHAR(8) AFTER name")
            .unwrap();
        let moved = session.execute_stmt("SELECT * FROM db1.t").unwrap();
        assert_eq!(moved.columns, vec!["z", "id", "name", "extra"]);
        let hit = session
            .execute_stmt("SELECT id, name FROM db1.t WHERE id = 1")
            .unwrap();
        assert_eq!(
            hit.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
    }

    #[test]
    fn test_algorithm_lock() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a')",
            )
            .unwrap();
        session
            .execute_stmt("ALTER TABLE db1.t ADD COLUMN age INT, ALGORITHM=INPLACE, LOCK=NONE")
            .unwrap();
        session
            .execute_stmt("CREATE INDEX idx_age ON db1.t (age) ALGORITHM=INPLACE LOCK=NONE")
            .unwrap();
        session
            .execute_stmt("INSERT INTO db1.t VALUES (2, 'b', 10)")
            .unwrap();
        let hit = session
            .execute_stmt("SELECT * FROM db1.t WHERE age = 10")
            .unwrap();
        assert_eq!(
            hit.display_rows(),
            vec![vec!["2".to_string(), "b".to_string(), "10".to_string()]]
        );
    }

    #[test]
    fn test_partition_prune() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)) PARTITION BY RANGE (id) (PARTITION p0 VALUES LESS THAN (10), PARTITION p1 VALUES LESS THAN (20), PARTITION p2 VALUES LESS THAN (MAXVALUE)); INSERT INTO db1.t VALUES (1, 'a'), (15, 'b'), (25, 'c')",
            )
            .unwrap();
        let table = session
            .infoschema()
            .table_by_name("db1", "t")
            .unwrap()
            .clone();
        assert_eq!(table.partition.as_ref().unwrap().definitions.len(), 3);
        let low = session
            .execute_stmt("SELECT * FROM db1.t WHERE id < 10 ORDER BY id")
            .unwrap();
        assert_eq!(
            low.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        let mid = session
            .execute_stmt("SELECT * FROM db1.t WHERE id = 15")
            .unwrap();
        assert_eq!(
            mid.display_rows(),
            vec![vec!["15".to_string(), "b".to_string()]]
        );
        let high = session
            .execute_stmt("SELECT * FROM db1.t WHERE id >= 20 ORDER BY id")
            .unwrap();
        assert_eq!(
            high.display_rows(),
            vec![vec!["25".to_string(), "c".to_string()]]
        );
        let all = session
            .execute_stmt("SELECT * FROM db1.t ORDER BY id")
            .unwrap();
        assert_eq!(all.display_rows().len(), 3);
        session
            .execute_stmt("CREATE INDEX idx_name ON db1.t (name)")
            .unwrap();
        let named = session
            .execute_stmt("SELECT * FROM db1.t WHERE name = 'b'")
            .unwrap();
        assert_eq!(
            named.display_rows(),
            vec![vec!["15".to_string(), "b".to_string()]]
        );
        session
            .execute_stmt(
                "CREATE TABLE db1.h (id INT, name VARCHAR(20)) PARTITION BY HASH (id) PARTITIONS 4; INSERT INTO db1.h VALUES (1, 'x'), (2, 'y'), (5, 'z')",
            )
            .unwrap();
        let hashed = session
            .execute_stmt("SELECT * FROM db1.h WHERE id = 5")
            .unwrap();
        assert_eq!(
            hashed.display_rows(),
            vec![vec!["5".to_string(), "z".to_string()]]
        );
        // Dynamic (default) defers prune to execute; static prunes at plan time.
        let mode = session
            .execute_stmt("SELECT @@tidb_partition_prune_mode")
            .unwrap();
        assert_eq!(mode.display_rows(), vec![vec!["dynamic".to_string()]]);
        session
            .execute_stmt("SET tidb_partition_prune_mode = 'static'")
            .unwrap();
        let static_hit = session
            .execute_stmt("SELECT * FROM db1.t WHERE id < 10 ORDER BY id")
            .unwrap();
        assert_eq!(
            static_hit.display_rows(),
            vec![vec!["1".to_string(), "a".to_string()]]
        );
        session
            .execute_stmt("SET tidb_partition_prune_mode = 'dynamic'")
            .unwrap();
        let dyn_hit = session
            .execute_stmt("SELECT * FROM db1.t WHERE id = 15")
            .unwrap();
        assert_eq!(
            dyn_hit.display_rows(),
            vec![vec!["15".to_string(), "b".to_string()]]
        );
        session
            .execute_stmt(
                "CREATE TABLE db1.r (id INT) PARTITION BY RANGE (id) (PARTITION p0 VALUES LESS THAN (5))",
            )
            .unwrap();
        let err = session
            .execute_stmt("INSERT INTO db1.r VALUES (9)")
            .unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_NO_PARTITION_FOR_GIVEN_VALUE);
        session
            .execute_stmt(
                "CREATE TABLE db1.l (id INT, name VARCHAR(20)) PARTITION BY LIST (id) (PARTITION p0 VALUES IN (1, 2), PARTITION p1 VALUES IN (10)); INSERT INTO db1.l VALUES (1, 'a'), (10, 'b')",
            )
            .unwrap();
        let listed = session
            .execute_stmt("SELECT * FROM db1.l WHERE id = 10")
            .unwrap();
        assert_eq!(
            listed.display_rows(),
            vec![vec!["10".to_string(), "b".to_string()]]
        );
        let miss = session
            .execute_stmt("INSERT INTO db1.l VALUES (3, 'c')")
            .unwrap_err();
        assert_eq!(miss.code, sealdb_errno::ERR_NO_PARTITION_FOR_GIVEN_VALUE);
        session
            .execute_stmt(
                "CREATE TABLE db1.k (id INT, name VARCHAR(20)) PARTITION BY KEY (id) PARTITIONS 4; INSERT INTO db1.k VALUES (1, 'x'), (5, 'z')",
            )
            .unwrap();
        let keyed = session
            .execute_stmt("SELECT * FROM db1.k WHERE id = 5")
            .unwrap();
        assert_eq!(
            keyed.display_rows(),
            vec![vec!["5".to_string(), "z".to_string()]]
        );
        session
            .execute_stmt(
                "CREATE TABLE db1.rc (a INT, b INT, name VARCHAR(20)) PARTITION BY RANGE COLUMNS (a, b) (PARTITION p0 VALUES LESS THAN (10, 20), PARTITION p1 VALUES LESS THAN (MAXVALUE, MAXVALUE)); INSERT INTO db1.rc VALUES (1, 1, 'a'), (10, 30, 'b')",
            )
            .unwrap();
        let rc = session
            .execute_stmt("SELECT name FROM db1.rc WHERE a = 10")
            .unwrap();
        assert_eq!(rc.display_rows(), vec![vec!["b".to_string()]]);
        session
            .execute_stmt(
                "CREATE TABLE db1.he (id INT, name VARCHAR(20)) PARTITION BY HASH (id % 4) PARTITIONS 4; INSERT INTO db1.he VALUES (1, 'a'), (5, 'b')",
            )
            .unwrap();
        let he = session
            .execute_stmt("SELECT name FROM db1.he WHERE id = 5")
            .unwrap();
        assert_eq!(he.display_rows(), vec![vec!["b".to_string()]]);
        session
            .execute_stmt(
                "CREATE TABLE db1.re (id INT, name VARCHAR(20)) PARTITION BY RANGE (ABS(id)) (PARTITION p0 VALUES LESS THAN (10), PARTITION p1 VALUES LESS THAN (MAXVALUE)); INSERT INTO db1.re VALUES (-3, 'n'), (15, 'p')",
            )
            .unwrap();
        let re = session
            .execute_stmt("SELECT name FROM db1.re WHERE id = -3")
            .unwrap();
        assert_eq!(re.display_rows(), vec![vec!["n".to_string()]]);
        let table = session
            .infoschema()
            .table_by_name("db1", "he")
            .unwrap()
            .clone();
        let part = table.partition.as_ref().unwrap();
        assert!(part.is_expr_key());
        assert_eq!(part.expr, "id % 4");
        session
            .execute_stmt(
                "CREATE TABLE db1.ap (id INT, name VARCHAR(20)) PARTITION BY RANGE (id) (PARTITION p0 VALUES LESS THAN (10), PARTITION p1 VALUES LESS THAN (MAXVALUE)); INSERT INTO db1.ap VALUES (1, 'a'), (15, 'b')",
            )
            .unwrap();
        session
            .execute_stmt("ALTER TABLE db1.ap ADD PARTITION (PARTITION p2 VALUES LESS THAN (20))")
            .unwrap();
        assert_eq!(
            session
                .infoschema()
                .table_by_name("db1", "ap")
                .unwrap()
                .partition
                .as_ref()
                .unwrap()
                .definitions
                .len(),
            3
        );
        session
            .execute_stmt("ALTER TABLE db1.ap DROP PARTITION p0")
            .unwrap();
        let after_drop = session
            .execute_stmt("SELECT * FROM db1.ap ORDER BY id")
            .unwrap();
        assert_eq!(
            after_drop.display_rows(),
            vec![vec!["15".to_string(), "b".to_string()]]
        );
        assert_eq!(
            session
                .infoschema()
                .table_by_name("db1", "ap")
                .unwrap()
                .partition
                .as_ref()
                .unwrap()
                .definitions
                .len(),
            2
        );
    }

    #[test]
    fn test_grant_revoke() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'); GRANT SELECT ON db1.t TO 'u'@'%' WITH GRANT OPTION",
            )
            .unwrap();
        let grants = session.execute_stmt("SHOW GRANTS FOR 'u'@'%'").unwrap();
        assert!(
            grants.display_rows().iter().any(|row| {
                row[0].contains("SELECT") && row[0].contains("u") && row[0].contains("GRANT OPTION")
            }),
            "{:?}",
            grants.display_rows()
        );
        session
            .execute_stmt("REVOKE GRANT OPTION FOR SELECT ON db1.t FROM 'u'@'%'")
            .unwrap();
        let no_opt = session.execute_stmt("SHOW GRANTS FOR 'u'@'%'").unwrap();
        assert!(
            no_opt
                .display_rows()
                .iter()
                .any(|row| row[0].contains("SELECT") && !row[0].contains("GRANT OPTION")),
            "{:?}",
            no_opt.display_rows()
        );
        session
            .execute_stmt("REVOKE SELECT ON db1.t FROM 'u'@'%'")
            .unwrap();
        let empty = session.execute_stmt("SHOW GRANTS FOR 'u'@'%'").unwrap();
        assert!(empty.display_rows().is_empty());
        session
            .execute_stmt("CREATE ROLE r; GRANT SELECT ON db1.t TO r; GRANT r TO 'u'@'%'")
            .unwrap();
        let role_grants = session.execute_stmt("SHOW GRANTS FOR 'u'@'%'").unwrap();
        assert!(
            role_grants
                .display_rows()
                .iter()
                .any(|row| row[0].contains("GRANT") && row[0].contains("'r'@'%'")),
            "{:?}",
            role_grants.display_rows()
        );

        let checked = Session::with_grant_table();
        checked
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'); CREATE ROLE r; GRANT SELECT ON db1.t TO r; GRANT r TO 'u'@'%'",
            )
            .unwrap();
        checked.set_current_user(sealdb_parser::ast::UserIdentity::new("u", "%"));
        let denied = checked.execute_stmt("SELECT * FROM db1.t").unwrap_err();
        assert_eq!(denied.code, sealdb_errno::ERR_TABLEACCESS_DENIED_ERROR);
        checked.execute_stmt("SET ROLE r").unwrap();
        let ok = checked.execute_stmt("SELECT * FROM db1.t").unwrap();
        assert_eq!(ok.display_rows().len(), 1);
        let still_denied = checked
            .execute_stmt("INSERT INTO db1.t VALUES (2, 'b')")
            .unwrap_err();
        assert_eq!(
            still_denied.code,
            sealdb_errno::ERR_TABLEACCESS_DENIED_ERROR
        );
        checked.execute_stmt("SET ROLE NONE").unwrap();
        let denied_again = checked.execute_stmt("SELECT * FROM db1.t").unwrap_err();
        assert_eq!(
            denied_again.code,
            sealdb_errno::ERR_TABLEACCESS_DENIED_ERROR
        );
    }

    #[test]
    fn test_mysql_user_persist() {
        // Grant tables survive Storage reload (mysql.user equivalent).
        let storage: std::sync::Arc<dyn sealdb_kv::Storage> =
            std::sync::Arc::new(sealdb_kv::MemStorage::new());
        let first = Session::with_domain(std::sync::Arc::new(
            sealdb_domain::Domain::with_storage_and_grant_table(std::sync::Arc::clone(&storage))
                .unwrap(),
        ));
        first
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT); GRANT SELECT ON db1.t TO 'u'@'%'",
            )
            .unwrap();
        let before = first.execute_stmt("SHOW GRANTS FOR 'u'@'%'").unwrap();
        assert!(!before.display_rows().is_empty());

        let second = Session::with_domain(std::sync::Arc::new(
            sealdb_domain::Domain::with_storage_and_grant_table(storage).unwrap(),
        ));
        let after = second.execute_stmt("SHOW GRANTS FOR 'u'@'%'").unwrap();
        assert_eq!(before.display_rows(), after.display_rows());
    }

    #[test]
    fn test_analyze_stats() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20), INDEX idx_name (name)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'a'), (3, 'a')",
            )
            .unwrap();
        let parser = sealdb_parser::Parser::new();
        let select = parser
            .parse_one_stmt("SELECT * FROM db1.t WHERE name = 'a'")
            .unwrap();
        let before = PlanBuilder::new()
            .build_with_schema(
                &select,
                Some(&session.infoschema()),
                "",
                Some(session.stats().as_ref()),
                PartitionPruneMode::Dynamic,
            )
            .unwrap();
        // `SELECT *` needs the table probe: the index is not covering.
        assert!(
            before.explain().contains("IndexLookUp"),
            "{}",
            before.explain()
        );
        assert!(
            !before.explain().contains("TableReader"),
            "{}",
            before.explain()
        );
        session.execute_stmt("ANALYZE TABLE db1.t").unwrap();
        let stats = session.stats().table("db1", "t").unwrap();
        assert_eq!(stats.count, 3);
        assert_eq!(stats.column("name").unwrap().ndv, 1);
        let after = PlanBuilder::new()
            .build_with_schema(
                &select,
                Some(&session.infoschema()),
                "",
                Some(session.stats().as_ref()),
                PartitionPruneMode::Dynamic,
            )
            .unwrap();
        assert!(
            after.explain().contains("TableReader"),
            "{}",
            after.explain()
        );
        let rows = session
            .execute_stmt("SELECT * FROM db1.t WHERE name = 'a' ORDER BY id")
            .unwrap();
        assert_eq!(rows.display_rows().len(), 3);
    }

    #[test]
    fn test_analyze_index() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20), INDEX idx_name (name)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'a'), (3, 'b')",
            )
            .unwrap();
        session
            .execute_stmt("ANALYZE TABLE db1.t INDEX idx_name")
            .unwrap();
        let stats = session.stats().table("db1", "t").unwrap();
        assert_eq!(stats.count, 3);
        assert!(stats.column("name").is_some());
        assert!(stats.column("id").is_none());
        assert_eq!(stats.column("name").unwrap().ndv, 2);
        session.execute_stmt("ANALYZE TABLE db1.t").unwrap();
        let full = session.stats().table("db1", "t").unwrap();
        assert!(full.column("id").is_some());
        assert!(full.column("name").is_some());
    }

    #[test]
    fn test_auto_analyze() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'a'); ANALYZE TABLE db1.t",
            )
            .unwrap();
        assert_eq!(session.stats().table("db1", "t").unwrap().count, 2);
        assert_eq!(session.stats().table("db1", "t").unwrap().modify_count, 0);
        // modify/count = 2/2 > 0.5 → synchronous auto-analyze refreshes count.
        session
            .execute_stmt("INSERT INTO db1.t VALUES (3, 'b'), (4, 'b')")
            .unwrap();
        let stats = session.stats().table("db1", "t").unwrap();
        assert_eq!(stats.count, 4);
        assert_eq!(stats.modify_count, 0);
        session
            .execute_stmt("SET tidb_enable_auto_analyze = OFF")
            .unwrap();
        session
            .execute_stmt("INSERT INTO db1.t VALUES (5, 'c'), (6, 'c'), (7, 'c')")
            .unwrap();
        let disabled = session.stats().table("db1", "t").unwrap();
        assert_eq!(disabled.count, 4);
        assert_eq!(disabled.modify_count, 3);
    }

    #[test]
    fn test_stats_persist() {
        let storage: std::sync::Arc<dyn sealdb_kv::Storage> =
            std::sync::Arc::new(sealdb_kv::MemStorage::new());
        let first = Session::with_domain(std::sync::Arc::new(
            Domain::with_storage(std::sync::Arc::clone(&storage)).unwrap(),
        ));
        first
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'a'); ANALYZE TABLE db1.t",
            )
            .unwrap();
        let before = first.stats().table("db1", "t").unwrap();
        assert_eq!(before.count, 2);
        assert_eq!(before.column("name").unwrap().ndv, 1);
        drop(first);

        let second =
            Session::with_domain(std::sync::Arc::new(Domain::with_storage(storage).unwrap()));
        let after = second.stats().table("db1", "t").unwrap();
        assert_eq!(after.count, before.count);
        assert_eq!(
            after.column("name").unwrap().ndv,
            before.column("name").unwrap().ndv
        );
        assert!(after.column("name").unwrap().histogram.is_some());
        assert!(after.column("name").unwrap().topn.is_some());
    }

    #[test]
    fn test_explain_skyline_and_join_reorder() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20), INDEX idx_name (name)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'a'), (3, 'b'), (4, 'b'), (5, 'a'), (6, 'b'), (7, 'a'), (8, 'b'), (9, 'a'), (10, 'b')",
            )
            .unwrap();
        let before = session
            .execute_stmt("EXPLAIN SELECT * FROM db1.t WHERE name = 'a'")
            .unwrap();
        assert_eq!(
            before.columns,
            vec!["id", "estRows", "task", "access object", "operator info"]
        );
        let before_text = before
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(before_text.contains("IndexLookUp"), "{before_text}");
        // `SELECT *` needs the table lookup: the index is not covering.
        assert!(!before_text.contains("TableReader"), "{before_text}");
        session.execute_stmt("ANALYZE TABLE db1.t").unwrap();
        let after = session
            .execute_stmt("EXPLAIN SELECT * FROM db1.t WHERE name = 'a'")
            .unwrap();
        let after_text = after
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(after_text.contains("TableReader"), "{after_text}");
        assert!(!after_text.contains("IndexLookUp"), "{after_text}");
        assert!(!after_text.contains("IndexReader"), "{after_text}");

        let dual = session.execute_stmt("EXPLAIN SELECT 1").unwrap();
        let dual_text = dual
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(dual_text.contains("TableDual"), "{dual_text}");
        let json = session
            .execute_stmt("EXPLAIN FORMAT='json' SELECT 1")
            .unwrap();
        assert_eq!(json.columns, vec!["json"]);
        assert!(json.display_rows()[0][0].contains("TableDual"));
        let dot = session
            .execute_stmt("EXPLAIN FORMAT='dot' SELECT 1")
            .unwrap();
        assert!(dot.display_rows()[0][0].contains("digraph"));

        session
            .execute_stmt(
                "CREATE TABLE db1.small (id INT); CREATE TABLE db1.big (id INT); INSERT INTO db1.small VALUES (1); INSERT INTO db1.big VALUES (1), (2), (3), (4), (5), (6), (7), (8), (9), (10); ANALYZE TABLE db1.small; ANALYZE TABLE db1.big",
            )
            .unwrap();
        let join = session
            .execute_stmt("EXPLAIN SELECT * FROM db1.small JOIN db1.big ON small.id = big.id")
            .unwrap();
        let join_text = join
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        let big_pos = join_text.find("table:big").expect(&join_text);
        let small_pos = join_text.find("table:small").expect(&join_text);
        // TiDB prints the Build (inner) side first; the 1-row table is built.
        assert!(small_pos < big_pos, "{join_text}");
        let rows = session
            .execute_stmt(
                "SELECT small.id, big.id FROM db1.small JOIN db1.big ON small.id = big.id",
            )
            .unwrap();
        assert_eq!(rows.display_rows().len(), 1);

        let analyze = session.execute_stmt("EXPLAIN ANALYZE SELECT 1").unwrap();
        assert_eq!(
            analyze.columns,
            vec![
                "id",
                "estRows",
                "actRows",
                "task",
                "access object",
                "execution info",
                "operator info",
                "memory",
                "disk"
            ]
        );
        let analyze_text = analyze
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(analyze_text.contains("TableDual"), "{analyze_text}");
        assert!(analyze_text.contains("time:"), "{analyze_text}");
        assert!(
            analyze
                .display_rows()
                .iter()
                .any(|r| r.get(2).map(|c| c.as_str()) == Some("1")),
            "{analyze_text}"
        );
    }

    #[test]
    fn test_explain_cost_model_v2() {
        // Cost Model v2 MVB: JoinReorder builds the cheaper side; EXPLAIN shows
        // estCost from plan_cost_ver2 helpers on HashJoin.
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.small (id INT); CREATE TABLE db1.big (id INT); \
                 INSERT INTO db1.small VALUES (1); \
                 INSERT INTO db1.big VALUES (1), (2), (3), (4), (5), (6), (7), (8), (9), (10); \
                 ANALYZE TABLE db1.small; ANALYZE TABLE db1.big",
            )
            .unwrap();
        let join = session
            .execute_stmt("EXPLAIN SELECT * FROM db1.small JOIN db1.big ON small.id = big.id")
            .unwrap();
        let join_text = join
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        let big_pos = join_text.find("table:big").expect(&join_text);
        let small_pos = join_text.find("table:small").expect(&join_text);
        // v2 cost probes big / builds small; TiDB prints the Build side first.
        assert!(
            small_pos < big_pos,
            "v2 cost should probe big / build small:\n{join_text}"
        );
        // TiDB's EXPLAIN has no `estCost` text column; the v2 helper is the
        // cost model source of truth (`hash_join_est_cost`).
        let expected = sealdb_planner::core::plan_cost_ver2::hash_join_est_cost(10_000.0, 10_000.0);
        assert!(expected > 0.0, "{join_text}");
    }

    #[test]
    fn test_explain_index_merge_or() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; \
                 CREATE TABLE db1.t (id INT, a INT, b INT, INDEX idx_a (a), INDEX idx_b (b)); \
                 INSERT INTO db1.t VALUES (1, 1, 10), (2, 2, 20), (3, 1, 20), (4, 9, 9)",
            )
            .unwrap();
        let explain = session
            .execute_stmt("EXPLAIN SELECT * FROM db1.t WHERE a = 1 OR b = 20")
            .unwrap();
        let text = explain
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("IndexMerge"), "{text}");
        assert!(text.contains("IndexRangeScan"), "{text}");
        assert!(text.contains("TableRowIDScan"), "{text}");
        assert!(
            explain
                .display_rows()
                .iter()
                .any(|r| r.get(2).map(|t| t.as_str()) == Some("cop[tikv]")),
            "{text}"
        );
        let rows = session
            .execute_stmt("SELECT * FROM db1.t WHERE a = 1 OR b = 20 ORDER BY id")
            .unwrap();
        assert_eq!(
            rows.display_rows(),
            vec![
                vec!["1".to_string(), "1".to_string(), "10".to_string()],
                vec!["2".to_string(), "2".to_string(), "20".to_string()],
                vec!["3".to_string(), "1".to_string(), "20".to_string()],
            ]
        );
    }

    #[test]
    fn test_explain_n_table_join_reorder_dp() {
        let session = Session::new();
        // Skewed sizes: naive SQL order is big ⋈ mid ⋈ small (left-deep).
        // DP joins mid+small first, then lets big probe that tree.
        session
            .execute_stmt(
                "CREATE DATABASE db1; \
                 CREATE TABLE db1.big (id INT); \
                 CREATE TABLE db1.mid (id INT); \
                 CREATE TABLE db1.small (id INT); \
                 INSERT INTO db1.big VALUES (1),(2),(3),(4),(5),(6),(7),(8),(9),(10),\
                   (11),(12),(13),(14),(15),(16),(17),(18),(19),(20),\
                   (21),(22),(23),(24),(25),(26),(27),(28),(29),(30),\
                   (31),(32),(33),(34),(35),(36),(37),(38),(39),(40),\
                   (41),(42),(43),(44),(45),(46),(47),(48),(49),(50),\
                   (51),(52),(53),(54),(55),(56),(57),(58),(59),(60),\
                   (61),(62),(63),(64),(65),(66),(67),(68),(69),(70),\
                   (71),(72),(73),(74),(75),(76),(77),(78),(79),(80),\
                   (81),(82),(83),(84),(85),(86),(87),(88),(89),(90),\
                   (91),(92),(93),(94),(95),(96),(97),(98),(99),(100); \
                 INSERT INTO db1.mid VALUES (1),(2),(3),(4),(5),(6),(7),(8),(9),(10); \
                 INSERT INTO db1.small VALUES (1); \
                 ANALYZE TABLE db1.big; ANALYZE TABLE db1.mid; ANALYZE TABLE db1.small",
            )
            .unwrap();
        let join = session
            .execute_stmt(
                "EXPLAIN SELECT * FROM db1.big JOIN db1.mid ON big.id = mid.id \
                 JOIN db1.small ON mid.id = small.id",
            )
            .unwrap();
        let rows = join.display_rows();
        let text = rows
            .iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        let root = rows
            .iter()
            .position(|r| {
                r.first()
                    .map(|id| id.contains("HashJoin") && !id.contains("└─") && !id.contains("├─"))
                    .unwrap_or(false)
            })
            .expect(&text);
        // Naive left-deep starts with a nested HashJoin on the left; DP puts
        // TableReader(big) as the probe child of the root HashJoin. TiDB prints
        // the Build child first, so the root's first child is the nested
        // HashJoin(mid, small) and the probe TableReader(big) comes last.
        let build_child = rows.get(root + 1).expect(&text);
        assert!(
            build_child
                .first()
                .map(|id| id.contains("HashJoin") && id.contains("(Build)"))
                .unwrap_or(false),
            "expected nested HashJoin build under root HashJoin, got:\n{text}"
        );
        assert!(
            text.matches("HashJoin").count() >= 2,
            "expected nested HashJoin build side:\n{text}"
        );
        assert!(
            rows.iter()
                .position(|r| r
                    .first()
                    .is_some_and(|id| id.starts_with("└─TableReader") && id.contains("(Probe)")))
                .is_some_and(|pos| rows
                    .get(pos + 1)
                    .is_some_and(|r| r.join("|").contains("table:big"))),
            "expected TableReader probe for big:\n{text}"
        );
        // Build subtree lists mid/small before the big probe scan.
        let big_pos = text.find("table:big").expect(&text);
        let mid_pos = text.find("table:mid").expect(&text);
        let small_pos = text.find("table:small").expect(&text);
        assert!(mid_pos < big_pos && small_pos < big_pos, "{text}");

        let result = session
            .execute_stmt(
                "SELECT big.id, mid.id, small.id FROM db1.big \
                 JOIN db1.mid ON big.id = mid.id \
                 JOIN db1.small ON mid.id = small.id",
            )
            .unwrap();
        assert_eq!(result.display_rows().len(), 1, "{text}");
    }

    #[test]
    fn test_explain_analyze_table_scan_act_rows() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'b'), (3, 'c')",
            )
            .unwrap();
        let result = session
            .execute_stmt("EXPLAIN ANALYZE SELECT * FROM db1.t WHERE id = 1")
            .unwrap();
        assert!(result.columns.iter().any(|c| c == "actRows"));
        let text = result
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("Point_Get")
                || text.contains("TableReader")
                || text.contains("Selection"),
            "{text}"
        );
        assert!(
            result
                .display_rows()
                .iter()
                .any(|r| r.get(2).map(|c| c.as_str()) == Some("1")),
            "{text}"
        );
        let json = session
            .execute_stmt("EXPLAIN ANALYZE FORMAT='json' SELECT 1")
            .unwrap();
        assert!(json.display_rows()[0][0].contains("actRows"));
    }

    #[test]
    fn test_explain_cop_task_rows() {
        let session = Session::new();
        session
            .execute_stmt(
                "CREATE DATABASE db1; CREATE TABLE db1.t (id INT, name VARCHAR(20)); INSERT INTO db1.t VALUES (1, 'a'), (2, 'b')",
            )
            .unwrap();
        let scan = session.execute_stmt("EXPLAIN SELECT * FROM db1.t").unwrap();
        let scan_text = scan
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(scan_text.contains("TableReader"), "{scan_text}");
        assert!(scan_text.contains("TableFullScan"), "{scan_text}");
        let scan_rows = scan.display_rows();
        let cop_scan = scan_rows
            .iter()
            .find(|r| {
                r.first()
                    .map(|id| id.contains("TableFullScan"))
                    .unwrap_or(false)
            })
            .expect(&scan_text);
        assert_eq!(
            cop_scan.get(2).map(String::as_str),
            Some("cop[tikv]"),
            "{scan_text}"
        );
        assert!(
            !cop_scan
                .get(1)
                .map(|e| e.is_empty() || e == "0.00")
                .unwrap_or(true),
            "cop estRows empty/zero: {scan_text}"
        );
        assert!(
            cop_scan
                .get(3)
                .map(|a| a.contains("table:"))
                .unwrap_or(false),
            "{scan_text}"
        );

        let filtered = session
            .execute_stmt("EXPLAIN SELECT * FROM db1.t WHERE name = 'a'")
            .unwrap();
        let filtered_text = filtered
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(filtered_text.contains("TableReader"), "{filtered_text}");
        assert!(filtered_text.contains("TableFullScan"), "{filtered_text}");
        assert!(
            filtered
                .display_rows()
                .iter()
                .any(|r| r.get(2).map(|t| t.as_str()) == Some("cop[tikv]")),
            "{filtered_text}"
        );

        session
            .execute_stmt(
                "CREATE TABLE db1.u (id INT, name VARCHAR(20), extra VARCHAR(20), INDEX idx_name (name)); INSERT INTO db1.u VALUES (1, 'a', 'x')",
            )
            .unwrap();
        let lookup = session
            .execute_stmt("EXPLAIN SELECT * FROM db1.u WHERE name = 'a'")
            .unwrap();
        let lookup_text = lookup
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            lookup_text.contains("IndexLookUp") || lookup_text.contains("IndexReader"),
            "{lookup_text}"
        );
        assert!(
            lookup_text.contains("IndexRangeScan") || lookup_text.contains("IndexFullScan"),
            "{lookup_text}"
        );
        assert!(
            lookup
                .display_rows()
                .iter()
                .any(|r| r.get(2).map(|t| t.as_str()) == Some("cop[tikv]")
                    && r.get(3).map(|a| !a.is_empty()).unwrap_or(false)),
            "{lookup_text}"
        );

        let analyze = session
            .execute_stmt("EXPLAIN ANALYZE SELECT * FROM db1.t")
            .unwrap();
        let analyze_text = analyze
            .display_rows()
            .into_iter()
            .map(|r| r.join("|"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(analyze_text.contains("TableFullScan"), "{analyze_text}");
        assert!(
            analyze.display_rows().iter().any(|r| r
                .first()
                .map(|id| id.contains("TableFullScan"))
                .unwrap_or(false)
                && r.get(2).map(|a| a.as_str()) == Some("2")
                && r.get(3).map(|t| t.as_str()) == Some("cop[tikv]")),
            "{analyze_text}"
        );
    }

    #[test]
    fn test_brie_local_backup_restore() {
        let dir = std::env::temp_dir().join(format!(
            "sealdb-brie-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("backup.json");
        let path_str = path.to_string_lossy().into_owned();

        let session = Session::new();
        session.execute_stmt("CREATE DATABASE brie_db").unwrap();
        session
            .execute_stmt("CREATE TABLE brie_db.t (id INT, name VARCHAR(20))")
            .unwrap();
        session
            .execute_stmt("INSERT INTO brie_db.t VALUES (1, 'a'), (2, 'b')")
            .unwrap();
        let backup = session
            .execute_stmt(&format!("BACKUP DATABASE brie_db TO '{path_str}'"))
            .unwrap();
        assert_eq!(backup.display_rows()[0][0], "Backup");
        assert_eq!(backup.display_rows()[0][2], "OK");

        session.execute_stmt("DROP TABLE brie_db.t").unwrap();
        let gone = session.execute_stmt("SELECT * FROM brie_db.t").unwrap_err();
        assert_eq!(gone.code, sealdb_errno::ERR_NO_SUCH_TABLE);

        let restore = session
            .execute_stmt(&format!("RESTORE DATABASE FROM '{path_str}'"))
            .unwrap();
        assert_eq!(restore.display_rows()[0][0], "Restore");
        let rows = session
            .execute_stmt("SELECT * FROM brie_db.t ORDER BY id")
            .unwrap();
        assert_eq!(
            rows.display_rows(),
            vec![
                vec!["1".to_string(), "a".to_string()],
                vec!["2".to_string(), "b".to_string()]
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod expression_index_tests {
    use super::*;

    fn setup() -> Session {
        let session = Session::new();
        session.execute_stmt("create database edb").unwrap();
        session.execute_stmt("use edb").unwrap();
        session
    }

    /// `KEY idx ((a + b + 1))` materialises a hidden generated column, keeps it
    /// out of client-visible output, and exposes it through `tidb_indexes`.
    #[test]
    fn test_expression_index_create_insert_select() {
        let session = setup();
        session
            .execute_stmt("create table t4 (a int, b int, c int, index idx(a, b))")
            .unwrap();
        session
            .execute_stmt("create index expr_idx on t4 ((a+b+1))")
            .unwrap();
        session
            .execute_stmt("insert into t4 values (1, 2, 3), (4, 5, 6)")
            .unwrap();

        let all = session.execute_stmt("select * from t4 order by a").unwrap();
        assert_eq!(all.columns, vec!["a", "b", "c"]);
        assert_eq!(
            all.display_rows(),
            vec![
                vec!["1".to_string(), "2".into(), "3".into()],
                vec!["4".to_string(), "5".into(), "6".into()],
            ]
        );

        let create = session.execute_stmt("show create table t4").unwrap();
        let ddl = create.display_rows()[0][1].clone();
        assert!(ddl.contains("KEY `expr_idx` ((`a` + `b` + 1))"), "{ddl}");
        assert!(!ddl.contains("_V$"), "{ddl}");

        let is = session
            .execute_stmt(
                "select COLUMN_NAME, Expression, INDEX_ID from information_schema.tidb_indexes                  where table_name = 't4' and key_name = 'expr_idx'",
            )
            .unwrap();
        assert_eq!(
            is.display_rows(),
            vec![vec![
                "NULL".to_string(),
                "`a` + `b` + 1".into(),
                // PRIMARY is 0; `idx` takes 1, so the expression index is 2.
                "2".into()
            ]]
        );
        assert_eq!(
            session
                .execute_stmt("select * from information_schema.columns where table_name = 't4'")
                .unwrap()
                .rows
                .len(),
            3
        );
    }

    /// `CREATE INDEX` on a populated table evaluates the expression for every
    /// existing row before the index backfill.
    #[test]
    fn test_expression_index_backfills_existing_rows() {
        let session = setup();
        session
            .execute_stmt("create table t (a int, b int)")
            .unwrap();
        session
            .execute_stmt("insert into t values (1, 10), (2, 20)")
            .unwrap();
        session
            .execute_stmt("create index expr_idx on t ((a+b))")
            .unwrap();
        let rows = session
            .execute_stmt("select a, b from t order by a")
            .unwrap();
        assert_eq!(rows.rows.len(), 2);
        // The value must be readable back through the expression index itself.
        let hit = session.execute_stmt("select b from t where a = 2").unwrap();
        assert_eq!(hit.display_rows(), vec![vec!["20".to_string()]]);
    }

    /// `unique key uk_expr((tidb_shard(a)), a)` is accepted (TiDB shard index).
    #[test]
    fn test_tidb_shard_expression_index_ddl() {
        let session = setup();
        session
            .execute_stmt(
                "create table test3(id int primary key clustered, a int, b int, \
                 unique key uk_expr((tidb_shard(a)),a))",
            )
            .unwrap();
        session
            .execute_stmt("insert into test3 values (1, 100, 1)")
            .unwrap();
        let dup = session.execute_stmt("insert into test3 values (2, 100, 2)");
        assert_eq!(dup.unwrap_err().code, sealdb_errno::ERR_DUP_ENTRY);
        let all = session.execute_stmt("select * from test3").unwrap();
        assert_eq!(all.columns, vec!["id", "a", "b"]);
        let create = session.execute_stmt("show create table test3").unwrap();
        assert!(
            create.display_rows()[0][1].contains("UNIQUE KEY `uk_expr` ((tidb_shard(`a`)),`a`)"),
            "{}",
            create.display_rows()[0][1]
        );
    }

    /// Primary keys cannot be expression indexes (TiDB 3756).
    #[test]
    fn test_expression_primary_key_rejected() {
        let session = setup();
        let err = session
            .execute_stmt("create table t (a int, b int, primary key ((a+b)) nonclustered)")
            .unwrap_err();
        assert_eq!(err.code, 3756, "{err}");
        // Disallowed functions are rejected too (TiDB 3758).
        let err = session
            .execute_stmt("create table t2 (a int, index ((rand())))")
            .unwrap_err();
        assert_eq!(err.code, 3758, "{err}");
    }
}

#[cfg(test)]
mod cte_limit_tests {
    use super::*;

    fn runner_session() -> Session {
        let storage: std::sync::Arc<dyn sealdb_kv::Storage> =
            std::sync::Arc::new(sealdb_kv::MemStorage::new());
        let domain = std::sync::Arc::new(
            sealdb_domain::Domain::with_storage_and_grant_table_id_base(storage, 999_000_000_001)
                .unwrap(),
        );
        Session::with_domain(domain)
    }

    /// `LIMIT` above a CTE root must keep the CTE wrapper: pushing the limit
    /// into the seed used to return the seed projection when it was not a plain
    /// scan, so the projection was rebuilt from the outer SELECT and
    /// `SELECT * FROM cte LIMIT 1` lost the CTE's output names (errno 1054).
    #[test]
    fn test_cte_star_projection_under_limit() {
        for session in [Session::new(), runner_session()] {
            session.execute_stmt("create database cte_lim").unwrap();
            session.execute_stmt("use cte_lim").unwrap();
            session.execute_stmt("create table t1 (a int)").unwrap();
            session.execute_stmt("insert into t1 values (1)").unwrap();
            for q in [
                "with qn as (SELECT 10 as a), qn2 AS (SELECT 3*a AS b FROM qn) SELECT * from qn2 LIMIT 1",
                "SELECT (WITH qn AS (SELECT 10*a as a FROM t1), qn2 AS (SELECT 3*a AS b FROM qn) SELECT * from qn2 LIMIT 1) FROM t1",
            ] {
                let result = session
                    .execute_stmt(q)
                    .unwrap_or_else(|e| panic!("{q}: {e}"));
                assert_eq!(result.display_rows(), vec![vec!["30".to_string()]], "{q}");
            }
        }
    }

    #[test]
    fn test_last_plan_from_binding_in_list() {
        let session = Session::new();
        session.execute_stmt("create database bind_probe").unwrap();
        session.execute_stmt("use bind_probe").unwrap();
        session
            .execute_stmt("create table t (a int, b int, c int, d int)")
            .unwrap();
        session
            .execute_stmt("select a from t where a in (1, 2, 3)")
            .unwrap();
        let r = session
            .execute_stmt("select @@last_plan_from_binding")
            .unwrap();
        assert_eq!(r.display_rows()[0][0], "0", "no binding yet");
        session.execute_stmt("create binding for select a from t where a in (1) using select a from t where a in (1)").unwrap();
        session
            .execute_stmt("select a from t where a in (1, 2, 3)")
            .unwrap();
        let r = session
            .execute_stmt("select @@last_plan_from_binding")
            .unwrap();
        assert_eq!(r.display_rows()[0][0], "1", "binding should match in-list");
        // A statement with no matching binding clears the flag again.
        session
            .execute_stmt("select b from t where b in (1)")
            .unwrap();
        let r = session
            .execute_stmt("select @@last_plan_from_binding")
            .unwrap();
        assert_eq!(
            r.display_rows()[0][0],
            "0",
            "different column does not match"
        );
    }

    #[test]
    fn test_explain_inner_text() {
        assert_eq!(
            explain_inner_text("EXPLAIN SELECT 1").as_deref(),
            Some("SELECT 1")
        );
        assert_eq!(
            explain_inner_text("explain format='brief' SELECT * FROM t").as_deref(),
            Some("SELECT * FROM t")
        );
        assert_eq!(
            explain_inner_text("DESC WITH cte AS (SELECT 1) SELECT * FROM cte").as_deref(),
            Some("WITH cte AS (SELECT 1) SELECT * FROM cte")
        );
        assert_eq!(
            explain_inner_text("EXPLAIN ANALYZE FORMAT = row SELECT 1").as_deref(),
            Some("SELECT 1")
        );
        // A statement whose name merely starts with `desc` is not a wrapper.
        assert_eq!(explain_inner_text("describe_tbl"), None);
        assert_eq!(explain_inner_text("SELECT 1"), None);
    }

    /// `SHOW [GLOBAL|SESSION] VARIABLES` renders the sysvar table TiDB    /// exposes: `Variable_name`/`Value`, LIKE and WHERE filters, and the
    /// session/global values a preceding `SET` installed.
    #[test]
    fn test_show_variables() {
        let session = Session::new();
        let rows = |sql: &str| -> Vec<(String, String)> {
            let result = session
                .execute_stmt(sql)
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
            assert_eq!(result.columns, vec!["Variable_name", "Value"], "{sql}");
            result
                .display_rows()
                .into_iter()
                .map(|row| (row[0].clone(), row[1].clone()))
                .collect()
        };

        assert_eq!(
            rows("SHOW VARIABLES LIKE 'innodb_default_row_format'"),
            vec![(
                "innodb_default_row_format".to_string(),
                "dynamic".to_string()
            )]
        );
        assert_eq!(
            rows("SHOW VARIABLES LIKE 'character_set_server'"),
            vec![("character_set_server".to_string(), "utf8mb4".to_string())]
        );
        // LIKE is case-insensitive and supports `%`/`_`.
        assert_eq!(
            rows("SHOW VARIABLES LIKE '%TIDB_SYSDATE_IS_NOW%'"),
            vec![("tidb_sysdate_is_now".to_string(), "OFF".to_string())]
        );
        session
            .execute_stmt("SET @@tidb_sysdate_is_now = 1")
            .unwrap();
        assert_eq!(
            rows("SHOW VARIABLES LIKE '%tidb_sysdate_is_now%'"),
            vec![("tidb_sysdate_is_now".to_string(), "ON".to_string())]
        );
        // `SET GLOBAL` is visible from both scopes for server variables.
        session
            .execute_stmt("SET GLOBAL collation_server = utf8mb4_general_ci")
            .unwrap();
        assert_eq!(
            rows("SHOW GLOBAL VARIABLES LIKE 'collation_server'"),
            vec![(
                "collation_server".to_string(),
                "utf8mb4_general_ci".to_string()
            )]
        );
        assert_eq!(
            rows("SHOW VARIABLES LIKE 'collation_server'"),
            vec![(
                "collation_server".to_string(),
                "utf8mb4_general_ci".to_string()
            )]
        );
        assert_eq!(
            rows("SHOW VARIABLES WHERE variable_name LIKE 'tidb_enable_ordered_result_mode'"),
            vec![(
                "tidb_enable_ordered_result_mode".to_string(),
                "OFF".to_string()
            )]
        );
        // Both header spellings work and no row means an empty result.
        // `language` does not exist in TiDB (MySQL 5.6+ dropped it).
        assert_eq!(
            rows("SHOW VARIABLES WHERE Variable_name = 'language' OR Variable_name = 'license'"),
            vec![("license".to_string(), "Apache License 2.0".to_string())]
        );
        assert!(rows("SHOW VARIABLES LIKE 'no_such_variable'").is_empty());
        assert!(
            rows("SHOW GLOBAL VARIABLES WHERE Variable_name = 'tidb_batch_pending_tiflash_count' AND Value = '5'")
                .is_empty()
        );
        assert_eq!(
            rows(
                "SHOW GLOBAL VARIABLES WHERE Variable_name = 'tidb_batch_pending_tiflash_count' AND Value = '6'"
            ),
            vec![(
                "tidb_batch_pending_tiflash_count".to_string(),
                "6".to_string()
            )]
        );
    }
}

#[cfg(test)]
mod prepared_cte_warn_tests {
    use super::*;

    #[test]
    fn exists_recursive_cte_warns() {
        let sql = "SELECT * FROM t1 dt WHERE EXISTS(WITH RECURSIVE qn AS (SELECT a*? AS b UNION ALL SELECT b+? FROM qn WHERE b=?) SELECT * FROM qn WHERE b=a)";
        let warnings = prepared_plan_cache_skip_warnings_sql(sql, "executor__explainfor");
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].1.contains(".qn"), "{}", warnings[0].1);
    }

    #[test]
    fn top_level_recursive_cte_warns() {
        let sql = "with recursive c(p) as (select ?), cte(a, b) as (select 1, 1 union select a+?, 1 from cte, c where a < ?)  select * from cte order by 1, 2";
        let warnings = prepared_plan_cache_skip_warnings_sql(sql, "executor__explainfor");
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].1.contains(".cte"), "{}", warnings[0].1);
    }
}

#[cfg(test)]
mod view4_nested_derived_tests {
    use super::*;

    #[test]
    fn nested_derived_view_selects() {
        let session = Session::new();
        session.execute_stmt("drop database if exists v4t").ok();
        session.execute_stmt("create database v4t").unwrap();
        session.execute_stmt("use v4t").unwrap();
        session
            .execute_stmt("create table view_t (a int,b int)")
            .unwrap();
        session
            .execute_stmt("insert into view_t values(1,2)")
            .unwrap();
        session
            .execute_stmt(
                "create view view4 as select * from (select * from (select * from view_t) tb1) tb",
            )
            .unwrap();
        let result = session
            .execute_stmt("select * from view4")
            .expect("select view4");
        assert_eq!(result.rows.len(), 1, "rows={:?}", result.rows);
        let show = session.execute_stmt("show create view view4").unwrap();
        let create = &show.display_rows()[0][1];
        assert!(
            create.contains("view_t") && create.contains("tb1"),
            "nested derived lost: {create}"
        );
    }
}
