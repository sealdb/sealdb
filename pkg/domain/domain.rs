use crate::mdl::MdlTable;
use crate::schema_checker;
use sealdb_bindinfo::SessionBindingHandle;
use sealdb_ddl::execute_ddl;
use sealdb_errno::{ERR_TABLE_LOCKED, ERR_UNKNOWN_ERROR, Error, Result};
use sealdb_infoschema::InfoSchema;
use sealdb_kv::{MemStorage, Storage};
use sealdb_meta::{Job, JobState, Mutator, SequenceInfo, TableInfo};
use sealdb_parser::ast::Statement;
use sealdb_planner::InstancePlanCache;
use sealdb_privilege::{Manager, PRIVILEGE_KEY_PREFIX, PRIVILEGE_STORAGE_KEY, privilege_scan_end};
use sealdb_statistics::{Handle, STATS_STORAGE_KEY, STATS_TABLE_KEY_PREFIX, stats_table_scan_end};
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

/// TiDB 8.5 default `sql_mode`.
pub const DEFAULT_SQL_MODE: &str = "ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_AUTO_CREATE_USER,NO_ENGINE_SUBSTITUTION";

/// Domain-default system variables for `SET GLOBAL` / `@@GLOBAL.*` (MVB).
/// New sessions copy these into session-local state at construction.
#[derive(Clone, Debug)]
pub struct GlobalSysVars {
    pub sql_mode: String,
    pub enable_auto_analyze: bool,
    /// Default connection charset (`character_set_connection` / SET NAMES default).
    pub character_set_connection: String,
    /// `tidb_partition_prune_mode`; new sessions inherit this value.
    pub partition_prune_mode: String,
    /// `tidb_external_ts`: TSO used by external-timestamp reads (0 = unset).
    pub external_ts: u64,
    /// `tidb_enable_external_ts_read`: gate for external-timestamp snapshots.
    pub enable_external_ts_read: bool,
    /// Raw `SET GLOBAL <name> = <value>` assignments for variables that have no
    /// typed field (TiDB keeps them in `global_vars` too). `SHOW GLOBAL
    /// VARIABLES` and `@@GLOBAL.<name>` read this map.
    pub overrides: std::collections::BTreeMap<String, String>,
}

impl Default for GlobalSysVars {
    fn default() -> Self {
        Self {
            // TiDB 8.5 default: the MySQL 5.7 compatibility set TiDB ships with.
            sql_mode: DEFAULT_SQL_MODE.to_string(),
            enable_auto_analyze: true,
            character_set_connection: "utf8mb4".to_string(),
            partition_prune_mode: "dynamic".to_string(),
            external_ts: 0,
            enable_external_ts_read: false,
            overrides: std::collections::BTreeMap::new(),
        }
    }
}

/// Schema and NextGlobalID / NextHandle live in the `m` prefix of Storage
/// so `--store tikv` can reload tables after process restart.
pub struct Domain {
    /// Metadata/InfoSchema/job history/allocator caches. Queries take a shared
    /// read lock (`infoschema`, `ddl_jobs`, `peek_*`, allocator snapshots);
    /// DDL/allocator mutations take the exclusive write lock.
    inner: RwLock<Inner>,
    storage: Arc<dyn Storage>,
    privilege: Arc<Manager>,
    stats: Arc<Handle>,
    /// Serializes incremental stats persistence (drain + commit) across
    /// sessions so concurrent drains cannot reorder per-table writes.
    stats_persist: Mutex<()>,
    /// Serializes incremental privilege persistence (diff + commit).
    privilege_persist: Mutex<()>,
    /// Domain-shared SQL bindings (`CREATE BINDING` / `SHOW BINDINGS`).
    bind_handle: SessionBindingHandle,
    /// Domain-shared prepared plan cache (TiDB instance plan cache, MVB).
    plan_cache: Arc<InstancePlanCache>,
    /// `SET GLOBAL` defaults visible to new sessions and `@@GLOBAL.*`.
    global_vars: Mutex<GlobalSysVars>,
    /// In-memory metadata locks (DDL exclusive vs DML shared).
    mdl: Mutex<MdlTable>,
    /// Monotonic session ids for MDL holders.
    next_session_id: AtomicU64,
    /// Schema lease: Duration::ZERO disables 8027 checks (default).
    schema_lease: Mutex<SchemaLeaseState>,
    /// Set by `SHUTDOWN`; tidb-server listen loop exits when true.
    shutdown_requested: AtomicBool,
    /// Connection/session registry for `KILL`.
    connections: Mutex<HashMap<u64, ConnState>>,
    /// Explicit `LOCK TABLES` holds; distinct from short-lived MDL.
    table_locks: Mutex<TableLockTable>,
    /// `_tidb_rowid` shard state per table for the current allocation batch
    /// (TiDB `SHARD_ROW_ID_BITS` + `tidb_shard_allocate_step`).
    shard_allocs: Mutex<HashMap<i64, ShardAlloc>>,
    /// Bumped whenever a new allocation batch starts (transaction start).
    handle_batch: AtomicU64,
    /// Monotonic source of shard prefixes; only distinctness matters.
    next_shard: AtomicU64,
    /// `tidb_shard_allocate_step`: rows per shard prefix in one batch.
    shard_allocate_step: AtomicU64,
    /// `CREATE RESOURCE GROUP` registry (lowercase name → RU_PER_SEC).
    resource_groups: Mutex<HashMap<String, Option<u64>>>,
    /// `tidb_enable_resource_control` (TiDB 7.4+ defaults to ON).
    resource_control: AtomicBool,
    /// `tidb_analyze_skip_column_types`: column type names ANALYZE ignores.
    analyze_skip_column_types: Mutex<Vec<String>>,
    /// Statistics version stored with each table's last full ANALYZE, keyed by
    /// `schema.table` (TiDB keeps it in `mysql.stats_meta.version`).
    analyze_stats_versions: Mutex<HashMap<String, i32>>,
    /// `mysql.opt_rule_blacklist` / `mysql.expr_pushdown_blacklist` snapshot.
    /// `None` until the first load (lazy) or `ADMIN RELOAD`.
    planner_blacklist: Mutex<Option<sealdb_planner::PlannerBlacklist>>,
    /// Region start keys created by `SPLIT TABLE` / `SPLIT REGION`. TiKV skips
    /// a split key that already starts a region, so a repeated split of the
    /// same value reports no new region for it.
    split_boundaries: Mutex<HashSet<Vec<u8>>>,
    /// `ADMIN SET|UNSET BDR ROLE`: cluster-wide BDR role (empty when unset).
    bdr_role: Mutex<String>,
}

/// One shard allocation window: `remaining` row ids may still be drawn from
/// `shard` before a new prefix is chosen.
#[derive(Clone, Copy, Debug, Default)]
struct ShardAlloc {
    batch: u64,
    shard: u64,
    remaining: u64,
}

#[derive(Clone, Debug, Default)]
struct ConnState {
    /// Set by `KILL [CONNECTION|QUERY] id`.
    killed: bool,
}

/// In-memory LOCK TABLES registry keyed by lowercase `schema.table`.
#[derive(Default)]
struct TableLockTable {
    /// table_key → (holder session_id, write?)
    held: HashMap<String, (u64, bool)>,
    /// session_id → table keys held.
    by_session: HashMap<u64, HashSet<String>>,
}

/// MVB schema lease / reload hook state.
struct SchemaLeaseState {
    lease: Duration,
    expire_at: Instant,
}

struct Inner {
    meta: Mutator,
    infoschema: InfoSchema,
    /// Skip Storage writes of Mutator until COMMIT after in-txn DDL.
    defer_persist: bool,
    jobs: Vec<Job>,
    /// TiDB `AUTO_ID_CACHE` session cache: `table_id → (next, end, step)` for
    /// `AUTO_INCREMENT` allocation.
    /// `(next, end, batch step)` per table; ids are 128-bit so a
    /// `BIGINT UNSIGNED` column can allocate past `i64::MAX`.
    auto_id_chunks: HashMap<i64, (i128, i128, i64)>,
    auto_random_chunks: HashMap<i64, (i64, i64)>,
    /// The same cache for `_tidb_rowid` on heap tables.
    handle_chunks: HashMap<i64, (i64, i64, i64)>,
    /// Reserved `NEXTVAL` cache blocks: `table_id → (next, remaining, step)`.
    /// TiDB reserves `cache_value` values at a time and persists the block
    /// boundary in `SequenceInfo::next_value`.
    sequence_blocks: HashMap<i64, (i64, i64, i64)>,
}

/// Mutator + InfoSchema captured before the first DDL in an explicit
/// transaction. Restored on ROLLBACK so CREATE/DROP does not survive.
#[derive(Clone)]
pub struct SchemaSnap {
    meta: Mutator,
    infoschema: InfoSchema,
    jobs: Vec<Job>,
}

const META_START: &[u8] = b"m";
const META_END: &[u8] = b"n";

/// TiDB autoid allocator starting step (grows dynamically towards 2,000,000).
const DEFAULT_AUTO_ID_STEP: i64 = 30_000;

/// First id strictly after `cursor` that honours `@@auto_increment_increment` /
/// `@@auto_increment_offset` (TiDB `SeekToFirstAutoIDSigned`).
fn seek_first_auto_id(cursor: i128, increment: i64, offset: i64) -> i128 {
    let offset = i128::from(offset);
    let increment = i128::from(increment.max(1));
    let min = cursor.saturating_add(1).max(offset);
    if increment <= 1 {
        return min;
    }
    let rem = (min - offset) % increment;
    if rem == 0 {
        min
    } else {
        min.saturating_add(increment - rem)
    }
}

/// First value on a sequence's progression at or after `from`: values are
/// congruent to `start` modulo the increment, and a negative increment rounds
/// down. TiDB `SeekToFirstSequenceValue` does the same after RESTART/SETVAL.
fn sequence_seek(seq: &SequenceInfo, from: i128) -> i128 {
    let step = i128::from(seq.increment);
    if step == 0 {
        return from;
    }
    let start = i128::from(seq.start);
    let modulus = step.abs();
    let mut delta = (from - start) % modulus;
    if delta < 0 {
        delta += modulus;
    }
    if step > 0 { from + delta } else { from - delta }
}

/// Clamp an i128 sequence cursor to the storable `i64` range.
fn clamp_i128(value: i128) -> i64 {
    value.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

impl Domain {
    pub fn new() -> Self {
        Self::with_privilege(Manager::skip_with_grant())
    }

    pub fn with_grant_table() -> Self {
        Self::with_privilege(Manager::with_grant_table())
    }

    pub fn with_storage(storage: Arc<dyn Storage>) -> Result<Self> {
        Self::with_storage_and_privilege(storage, Manager::skip_with_grant(), 0)
    }

    pub fn with_storage_id_base(storage: Arc<dyn Storage>, id_base: i64) -> Result<Self> {
        Self::with_storage_and_privilege(storage, Manager::skip_with_grant(), id_base)
    }

    /// Like `with_grant_table` but keeps grants in the given Storage (mysql.user persist).
    pub fn with_storage_and_grant_table(storage: Arc<dyn Storage>) -> Result<Self> {
        Self::with_storage_and_privilege(storage, Manager::with_grant_table(), 0)
    }

    /// `with_storage_and_grant_table` with an explicit global-id base (test
    /// harnesses that share one storage across suites).
    pub fn with_storage_and_grant_table_id_base(
        storage: Arc<dyn Storage>,
        id_base: i64,
    ) -> Result<Self> {
        Self::with_storage_and_privilege(storage, Manager::with_grant_table(), id_base)
    }

    fn with_privilege(privilege: Manager) -> Self {
        Self::with_storage_and_privilege(Arc::new(MemStorage::new()), privilege, 0)
            .expect("memory meta load")
    }

    fn with_storage_and_privilege(
        storage: Arc<dyn Storage>,
        privilege: Manager,
        id_base: i64,
    ) -> Result<Self> {
        let mut meta = load_meta(storage.as_ref())?;
        if id_base > 0 && meta.get_global_id().unwrap_or(0) == 0 {
            meta.set_global_id(id_base);
        }
        // TiDB `bootstrap()`: the `mysql` system schema and its grant tables.
        if sealdb_ddl::bootstrap::bootstrap_system_tables(&mut meta)? {
            persist_meta(storage.as_ref(), &mut meta)?;
        }
        let infoschema = InfoSchema::from_meta(&meta)?;
        // Reload mysql.user-equivalent grant snapshot when present.
        if !privilege.skip_grant_table() {
            load_privileges(storage.as_ref(), &privilege)?;
        }
        let stats = Arc::new(Handle::new());
        load_stats(storage.as_ref(), &stats)?;
        let jobs = meta.list_ddl_jobs()?;
        Ok(Self {
            inner: RwLock::new(Inner {
                meta,
                infoschema,
                defer_persist: false,
                jobs,
                auto_id_chunks: HashMap::new(),
                auto_random_chunks: HashMap::new(),
                handle_chunks: HashMap::new(),
                sequence_blocks: HashMap::new(),
            }),
            storage,
            privilege: Arc::new(privilege),
            stats,
            stats_persist: Mutex::new(()),
            privilege_persist: Mutex::new(()),
            bind_handle: SessionBindingHandle::new(),
            plan_cache: Arc::new(InstancePlanCache::new()),
            global_vars: Mutex::new(GlobalSysVars::default()),
            mdl: Mutex::new(MdlTable::new()),
            next_session_id: AtomicU64::new(1),
            schema_lease: Mutex::new(SchemaLeaseState {
                lease: Duration::ZERO,
                expire_at: Instant::now(),
            }),
            shutdown_requested: AtomicBool::new(false),
            connections: Mutex::new(HashMap::new()),
            table_locks: Mutex::new(TableLockTable::default()),
            shard_allocs: Mutex::new(HashMap::new()),
            handle_batch: AtomicU64::new(0),
            next_shard: AtomicU64::new(1),
            shard_allocate_step: AtomicU64::new(u64::MAX),
            resource_groups: Mutex::new(HashMap::new()),
            resource_control: AtomicBool::new(true),
            analyze_skip_column_types: Mutex::new(Vec::new()),
            analyze_stats_versions: Mutex::new(HashMap::new()),
            planner_blacklist: Mutex::new(None),
            split_boundaries: Mutex::new(HashSet::new()),
            bdr_role: Mutex::new(String::new()),
        })
    }

    /// Mark that `SHUTDOWN` was requested ( server ops).
    pub fn request_shutdown(&self) {
        self.shutdown_requested.store(true, Ordering::SeqCst);
    }

    /// `ADMIN SET BDR ROLE <role>` / `ADMIN UNSET BDR ROLE` (empty clears it).
    pub fn set_bdr_role(&self, role: impl Into<String>) {
        *self.bdr_role.lock().expect("domain bdr role lock") = role.into();
    }

    /// Current cluster BDR role (`""` when unset).
    pub fn bdr_role(&self) -> String {
        self.bdr_role.lock().expect("domain bdr role lock").clone()
    }

    /// True after a successful `SHUTDOWN` statement.
    pub fn is_shutdown_requested(&self) -> bool {
        self.shutdown_requested.load(Ordering::SeqCst)
    }

    /// Start a new `_tidb_rowid` shard allocation batch (a transaction).
    pub fn begin_handle_batch(&self) {
        self.handle_batch.fetch_add(1, Ordering::SeqCst);
    }

    /// `tidb_shard_allocate_step`: continuous row ids that share one shard
    /// prefix (`u64::MAX` — the default — means one prefix per batch).
    pub fn shard_allocate_step(&self) -> u64 {
        self.shard_allocate_step.load(Ordering::SeqCst).max(1)
    }

    pub fn set_shard_allocate_step(&self, step: u64) {
        self.shard_allocate_step
            .store(step.max(1), Ordering::SeqCst);
    }

    /// Allocate the next `_tidb_rowid` of a `SHARD_ROW_ID_BITS` table: the low
    /// `64 - bits` bits stay monotonic, the high bits come from the batch's
    /// shard prefix, which changes every `tidb_shard_allocate_step` rows.
    pub fn next_sharded_handle(&self, table_id: i64, bits: u8) -> Result<i64> {
        let raw = self.next_handle(table_id)?;
        let bits = bits.min(63);
        if bits == 0 {
            return Ok(raw);
        }
        let batch = self.handle_batch.load(Ordering::SeqCst);
        let step = self.shard_allocate_step();
        let mut allocs = self.shard_allocs.lock().expect("domain shard alloc lock");
        let entry = allocs.entry(table_id).or_default();
        if entry.batch != batch || entry.remaining == 0 {
            let shard = self.next_shard.fetch_add(1, Ordering::SeqCst);
            *entry = ShardAlloc {
                batch,
                shard,
                remaining: step,
            };
        }
        entry.remaining -= 1;
        let shard = entry.shard;
        drop(allocs);
        let shift = 64 - bits as u32;
        let mask = if shift >= 64 {
            u64::MAX
        } else {
            (1u64 << shift) - 1
        };
        Ok((shard.wrapping_shl(shift) | ((raw as u64) & mask)) as i64)
    }

    /// `tidb_enable_resource_control`: gates `RESOURCE_GROUP()` hints.
    pub fn enable_resource_control(&self) -> bool {
        self.resource_control.load(Ordering::SeqCst)
    }

    pub fn set_enable_resource_control(&self, on: bool) {
        self.resource_control.store(on, Ordering::SeqCst);
    }

    /// Register a `CREATE RESOURCE GROUP`. Returns false when the name is taken.
    pub fn create_resource_group(&self, name: &str, ru_per_sec: Option<u64>) -> bool {
        self.resource_groups
            .lock()
            .expect("domain resource groups lock")
            .insert(name.to_ascii_lowercase(), ru_per_sec)
            .is_none()
    }

    /// `ALTER RESOURCE GROUP`: false when the group does not exist.
    pub fn alter_resource_group(&self, name: &str, ru_per_sec: Option<u64>) -> bool {
        let mut groups = self
            .resource_groups
            .lock()
            .expect("domain resource groups lock");
        match groups.get_mut(&name.to_ascii_lowercase()) {
            Some(slot) => {
                *slot = ru_per_sec;
                true
            }
            None => false,
        }
    }

    /// `DROP RESOURCE GROUP`: false when the group does not exist.
    pub fn drop_resource_group(&self, name: &str) -> bool {
        self.resource_groups
            .lock()
            .expect("domain resource groups lock")
            .remove(&name.to_ascii_lowercase())
            .is_some()
    }

    pub fn resource_group_exists(&self, name: &str) -> bool {
        let l = name.to_ascii_lowercase();
        l == "default"
            || self
                .resource_groups
                .lock()
                .expect("domain resource groups lock")
                .contains_key(&l)
    }

    /// Register a connection/session id for `KILL`.
    pub fn register_connection(&self, id: u64) {
        self.connections
            .lock()
            .expect("domain connections lock")
            .entry(id)
            .or_default();
    }

    /// `KILL` — mark connection/query for close. Returns false if id unknown.
    pub fn kill_connection(&self, id: u64) -> bool {
        let mut conns = self.connections.lock().expect("domain connections lock");
        if let Some(state) = conns.get_mut(&id) {
            state.killed = true;
            return true;
        }
        // Allow tests / admin to register-on-kill a synthetic id.
        conns.insert(id, ConnState { killed: true });
        true
    }

    /// True after `KILL` for this connection id.
    pub fn is_connection_killed(&self, id: u64) -> bool {
        self.connections
            .lock()
            .expect("domain connections lock")
            .get(&id)
            .is_some_and(|s| s.killed)
    }

    /// `LOCK TABLES` — acquire READ (shared) or WRITE (exclusive) table locks.
    pub fn lock_tables(&self, session_id: u64, locks: &[(String, bool)]) -> Result<()> {
        let mut table = self.table_locks.lock().expect("domain table locks");
        // MySQL: LOCK TABLES releases previous locks for this session first.
        table.unlock_session(session_id);
        for (key, _write) in locks {
            if let Some((holder, write)) = table.held.get(key)
                && *holder != session_id
            {
                let mode = if *write { "WRITE" } else { "READ" };
                let name = key.rsplit('.').next().unwrap_or(key);
                return Err(Error::new(
                    ERR_TABLE_LOCKED,
                    format!(
                        "Table '{name}' was locked in {mode} by server: localhost session: {holder}"
                    ),
                ));
            }
        }
        for (key, write) in locks {
            table.held.insert(key.clone(), (session_id, *write));
            table
                .by_session
                .entry(session_id)
                .or_default()
                .insert(key.clone());
        }
        Ok(())
    }

    /// `UNLOCK TABLES` / empty `ADMIN CLEANUP TABLE LOCK` — drop session locks.
    pub fn unlock_tables(&self, session_id: u64) {
        self.table_locks
            .lock()
            .expect("domain table locks")
            .unlock_session(session_id);
    }

    /// `ADMIN CLEANUP TABLE LOCK t[,…]` — drop locks on the listed tables.
    pub fn cleanup_table_locks(&self, table_keys: &[String]) {
        let mut table = self.table_locks.lock().expect("domain table locks");
        for key in table_keys {
            if let Some((holder, _)) = table.held.remove(key)
                && let Some(set) = table.by_session.get_mut(&holder)
            {
                set.remove(key);
                if set.is_empty() {
                    table.by_session.remove(&holder);
                }
            }
        }
    }

    /// True when `session_id` holds a `LOCK TABLES … READ` entry for the table.
    pub fn session_read_locks_table(&self, session_id: u64, table_key: &str) -> bool {
        self.table_locks
            .lock()
            .expect("domain table locks")
            .held
            .get(table_key)
            .is_some_and(|(holder, write)| *holder == session_id && !*write)
    }

    /// A LOCK TABLES hold on `table_key` by a different session:
    /// `Some((write, holder_session_id))`.
    pub fn other_session_table_lock(
        &self,
        session_id: u64,
        table_key: &str,
    ) -> Option<(bool, u64)> {
        let table = self.table_locks.lock().expect("domain table locks");
        let &(holder, write) = table.held.get(table_key)?;
        (holder != session_id).then_some((write, holder))
    }

    /// True when `session_id` currently holds a LOCK TABLES entry.
    pub fn session_holds_table_lock(&self, session_id: u64, table_key: &str) -> bool {
        self.table_locks
            .lock()
            .expect("domain table locks")
            .by_session
            .get(&session_id)
            .is_some_and(|s| s.contains(table_key))
    }

    /// Reload privilege cache from Storage (`FLUSH PRIVILEGES`).
    pub fn reload_privileges(&self) -> Result<()> {
        if self.privilege.skip_grant_table() {
            return Ok(());
        }
        load_privileges(self.storage.as_ref(), self.privilege.as_ref())?;
        // Direct `UPDATE mysql.user SET <X>_priv=…` edits reach the cache here.
        if self.privilege.apply_pending_global_privs() {
            self.persist_privileges()?;
        }
        Ok(())
    }

    /// Allocate a Domain-local session id for MDL tracking.
    pub fn alloc_session_id(&self) -> u64 {
        let id = self.next_session_id.fetch_add(1, Ordering::Relaxed);
        self.register_connection(id);
        id
    }

    /// Shared MDL for DML on `schema.table` (lowercase key).
    pub fn mdl_lock_shared(&self, table_key: &str, session_id: u64) -> Result<()> {
        self.mdl
            .lock()
            .expect("domain mdl lock")
            .lock_shared(table_key, session_id)
    }

    /// Exclusive MDL for DDL on `schema.table`.
    pub fn mdl_lock_exclusive(&self, table_key: &str, session_id: u64) -> Result<()> {
        self.mdl
            .lock()
            .expect("domain mdl lock")
            .lock_exclusive(table_key, session_id)
    }

    /// Release every MDL held by `session_id`.
    pub fn mdl_unlock_session(&self, session_id: u64) {
        self.mdl
            .lock()
            .expect("domain mdl lock")
            .unlock_session(session_id);
    }

    /// Configure schema lease duration. `Duration::ZERO` disables 8027.
    pub fn set_schema_lease(&self, lease: Duration) {
        let mut state = self.schema_lease.lock().expect("domain schema lease lock");
        state.lease = lease;
        if lease.is_zero() {
            state.expire_at = Instant::now();
        } else {
            state.expire_at = Instant::now() + lease;
        }
    }

    /// Refresh the lease expiry without reloading meta.
    pub fn touch_schema_lease(&self) {
        let mut state = self.schema_lease.lock().expect("domain schema lease lock");
        if !state.lease.is_zero() {
            state.expire_at = Instant::now() + state.lease;
        }
    }

    /// Return 8027 when the configured lease has elapsed.
    pub fn check_schema_lease(&self) -> Result<()> {
        let state = self.schema_lease.lock().expect("domain schema lease lock");
        if state.lease.is_zero() {
            return Ok(());
        }
        if Instant::now() > state.expire_at {
            return Err(schema_checker::expired());
        }
        Ok(())
    }

    /// Reload Mutator + InfoSchema from Storage and renew the lease (MVB).
    pub fn reload_schema_from_storage(&self) -> Result<()> {
        let mut meta = load_meta(self.storage.as_ref())?;
        // TiDB `bootstrap()`: the `mysql` system schema and its grant tables.
        if sealdb_ddl::bootstrap::bootstrap_system_tables(&mut meta)? {
            persist_meta(self.storage.as_ref(), &mut meta)?;
        }
        let infoschema = InfoSchema::from_meta(&meta)?;
        let jobs = meta.list_ddl_jobs()?;
        {
            let mut inner = self.inner.write().expect("domain reload lock");
            // Preserve NextGlobalID bump already in memory when Storage is empty.
            if meta.get_global_id().unwrap_or(0) == 0 {
                let current = inner.meta.get_global_id().unwrap_or(0);
                if current > 0 {
                    meta.set_global_id(current);
                }
            }
            inner.meta = meta;
            inner.infoschema = infoschema;
            inner.jobs = jobs;
            inner.defer_persist = false;
        }
        self.touch_schema_lease();
        Ok(())
    }

    /// Snapshot of Domain-default sysvars (`SET GLOBAL` / new-session defaults).
    pub fn global_vars(&self) -> GlobalSysVars {
        self.global_vars
            .lock()
            .expect("domain global vars lock")
            .clone()
    }

    /// Borrow Domain-default sysvars under the lock without cloning them. Used
    /// by per-statement sysvar reads that only need one field.
    pub fn with_global_vars<R>(&self, f: impl FnOnce(&GlobalSysVars) -> R) -> R {
        let globals = self.global_vars.lock().expect("domain global vars lock");
        f(&globals)
    }

    /// Read a raw `SET GLOBAL` assignment (variables without a typed field).
    pub fn global_override(&self, name: &str) -> Option<String> {
        let globals = self.global_vars.lock().expect("domain global vars lock");
        if let Some(value) = globals.overrides.get(name) {
            return Some(value.clone());
        }
        if name.bytes().any(|b| b.is_ascii_uppercase()) {
            return globals.overrides.get(&name.to_ascii_lowercase()).cloned();
        }
        None
    }

    /// Snapshot of every raw `SET GLOBAL` override. Sessions capture this at
    /// connect time: a session-scope sysvar reports the global value it saw
    /// when the session started, so a later `SET GLOBAL` only affects new
    /// connections (TiDB `loadCommonGlobalVariablesIfNeeded`).
    pub fn global_override_snapshot(&self) -> std::collections::BTreeMap<String, String> {
        self.global_vars
            .lock()
            .expect("domain global vars lock")
            .overrides
            .clone()
    }

    /// Record or clear (`value = None`) a raw `SET GLOBAL` assignment.
    pub fn set_global_override(&self, name: &str, value: Option<String>) {
        let mut globals = self.global_vars.lock().expect("domain global vars lock");
        let key = name.to_ascii_lowercase();
        match value {
            Some(value) => {
                globals.overrides.insert(key, value);
            }
            None => {
                globals.overrides.remove(&key);
            }
        }
    }

    /// Global password-reuse policy (`password_history` /
    /// `password_reuse_interval` sysvars; both default to 0).
    pub fn password_policy(&self) -> sealdb_privilege::PasswordPolicy {
        let read = |name: &str| {
            self.global_override(name)
                .and_then(|value| value.trim().parse::<i64>().ok())
                .unwrap_or(0)
        };
        sealdb_privilege::PasswordPolicy {
            history: read("password_history"),
            reuse_days: read("password_reuse_interval"),
            validate_password_enable: self
                .global_override("validate_password.enable")
                .is_some_and(|value| {
                    matches!(
                        value.trim().to_ascii_lowercase().as_str(),
                        "1" | "on" | "true"
                    )
                }),
            validate_password_length: self
                .global_override("validate_password.length")
                .and_then(|value| value.trim().parse::<u64>().ok())
                .unwrap_or(8),
        }
    }

    pub fn set_global_sql_mode(&self, mode: String) {
        self.global_vars
            .lock()
            .expect("domain global vars lock")
            .sql_mode = mode;
    }

    pub fn set_global_partition_prune_mode(&self, mode: String) {
        self.global_vars
            .lock()
            .expect("domain global vars lock")
            .partition_prune_mode = mode;
    }

    /// `SET GLOBAL tidb_external_ts = <ts>`.
    pub fn set_global_external_ts(&self, ts: u64) {
        self.global_vars
            .lock()
            .expect("domain global vars lock")
            .external_ts = ts;
    }

    /// `SET GLOBAL tidb_enable_external_ts_read = <on>`.
    pub fn set_global_enable_external_ts_read(&self, on: bool) {
        self.global_vars
            .lock()
            .expect("domain global vars lock")
            .enable_external_ts_read = on;
    }

    pub fn set_global_enable_auto_analyze(&self, on: bool) {
        self.global_vars
            .lock()
            .expect("domain global vars lock")
            .enable_auto_analyze = on;
    }

    pub fn set_global_character_set_connection(&self, charset: String) {
        self.global_vars
            .lock()
            .expect("domain global vars lock")
            .character_set_connection = charset;
    }

    pub fn privilege(&self) -> Arc<Manager> {
        Arc::clone(&self.privilege)
    }

    /// Shared SQL binding handle (TiDB bindinfo session/global handle, MVB Domain-shared).
    pub fn bind_handle(&self) -> &SessionBindingHandle {
        &self.bind_handle
    }

    /// Rows of the virtual `mysql.bind_info` table: the domain's global
    /// bindings in TiDB `BindInfo` column order.
    pub fn bind_info_rows(&self) -> (Vec<String>, Vec<Vec<sealdb_types::Datum>>) {
        let columns: Vec<String> = [
            "original_sql",
            "normalized_sql",
            "sql_digest",
            "plan_digest",
            "bind_sql",
            "status",
            "create_time",
            "update_time",
            "charset",
            "collation",
            "source",
            "sql_mode",
            "hint",
        ]
        .iter()
        .map(|column| column.to_string())
        .collect();
        let rows = self
            .bind_handle
            .all_bindings()
            .into_iter()
            .filter(|binding| binding.global)
            .map(|binding| {
                use sealdb_types::Datum;
                vec![
                    Datum::Bytes(binding.normalized_sql.clone().into_bytes()),
                    Datum::Bytes(binding.normalized_sql.into_bytes()),
                    Datum::Bytes(binding.sql_digest.into_bytes()),
                    Datum::Bytes(binding.plan_digest.into_bytes()),
                    Datum::Bytes(binding.display_bind_sql.into_bytes()),
                    Datum::Bytes(binding.status.into_bytes()),
                    Datum::Bytes(binding.create_time.into_bytes()),
                    Datum::Bytes(binding.update_time.into_bytes()),
                    Datum::Bytes(binding.charset.into_bytes()),
                    Datum::Bytes(binding.collation.into_bytes()),
                    Datum::Bytes(binding.source.into_bytes()),
                    Datum::Bytes(Vec::new()),
                    Datum::Bytes(Vec::new()),
                ]
            })
            .collect();
        (columns, rows)
    }

    /// Shared instance plan cache (cross-session hits for same SQL + schema version).
    pub fn plan_cache(&self) -> Arc<InstancePlanCache> {
        Arc::clone(&self.plan_cache)
    }

    /// Test hook: successful plan-cache hits on this Domain.
    pub fn plan_cache_hit_count(&self) -> u64 {
        self.plan_cache.hit_count()
    }

    /// Persist grant tables (TiDB mysql.user / db / tables_priv) to Storage
    /// incrementally: one KV key per changed account plus the global record.
    pub fn persist_privileges(&self) -> Result<()> {
        if self.privilege.skip_grant_table() {
            return Ok(());
        }
        let _guard = self
            .privilege_persist
            .lock()
            .expect("privilege persist lock");
        let changes = self.privilege.pending_persist_changes()?;
        if changes.is_empty() {
            return Ok(());
        }
        let mut txn = self.storage.begin()?;
        for (key, value) in &changes {
            match value {
                Some(bytes) => txn.set(key, bytes)?,
                None => txn.delete(key)?,
            }
        }
        txn.commit()?;
        self.privilege.commit_persist_changes(&changes);
        Ok(())
    }

    /// Persist dirty table statistics incrementally (TiDB mysql.stats_* rows):
    /// one KV key per changed/deleted table in a single transaction, instead of
    /// rewriting the whole stats snapshot blob.
    pub fn persist_stats(&self) -> Result<()> {
        let _guard = self.stats_persist.lock().expect("stats persist lock");
        let changes = self.stats.drain_changes()?;
        if changes.is_empty() {
            return Ok(());
        }
        let mut txn = self.storage.begin()?;
        for (key, value) in changes {
            match value {
                Some(bytes) => txn.set(&key, &bytes)?,
                None => txn.delete(&key)?,
            }
        }
        txn.commit()
    }

    pub fn stats(&self) -> Arc<Handle> {
        Arc::clone(&self.stats)
    }

    /// Region start keys created by `SPLIT TABLE` / `SPLIT REGION`.
    pub fn split_boundaries(&self) -> std::sync::MutexGuard<'_, HashSet<Vec<u8>>> {
        self.split_boundaries
            .lock()
            .expect("domain split boundaries lock")
    }

    /// Replace the `tidb_analyze_skip_column_types` list (lowercase names).
    pub fn set_analyze_skip_column_types(&self, types: Vec<String>) {
        *self
            .analyze_skip_column_types
            .lock()
            .expect("analyze skip column types lock") = types;
    }

    /// Column type names that manual ANALYZE leaves out.
    pub fn analyze_skip_column_types(&self) -> Vec<String> {
        self.analyze_skip_column_types
            .lock()
            .expect("analyze skip column types lock")
            .clone()
    }

    /// Statistics version stored with a table's statistics (`mysql.stats_meta`
    /// `version`), `None` before the first ANALYZE.
    pub fn table_analyze_version(&self, schema: &str, table: &str) -> Option<i32> {
        let key = format!(
            "{}.{}",
            schema.to_ascii_lowercase(),
            table.to_ascii_lowercase()
        );
        self.analyze_stats_versions
            .lock()
            .expect("analyze stats versions lock")
            .get(&key)
            .copied()
    }

    pub fn set_table_analyze_version(&self, schema: &str, table: &str, version: i32) {
        let key = format!(
            "{}.{}",
            schema.to_ascii_lowercase(),
            table.to_ascii_lowercase()
        );
        self.analyze_stats_versions
            .lock()
            .expect("analyze stats versions lock")
            .insert(key, version);
    }

    /// Cached `mysql.opt_rule_blacklist` / `mysql.expr_pushdown_blacklist`
    /// snapshot. `None` until a session loads it (`ADMIN RELOAD` or first use).
    pub fn planner_blacklist(&self) -> Option<sealdb_planner::PlannerBlacklist> {
        self.planner_blacklist
            .lock()
            .expect("domain planner blacklist lock")
            .clone()
    }

    /// Publish a fresh blacklist snapshot to the shared domain.
    pub fn set_planner_blacklist(&self, blacklist: sealdb_planner::PlannerBlacklist) {
        *self
            .planner_blacklist
            .lock()
            .expect("domain planner blacklist lock") = Some(blacklist);
    }

    pub fn infoschema(&self) -> InfoSchema {
        let mut is = self
            .inner
            .read()
            .expect("domain infoschema lock")
            .infoschema
            .clone();
        // Session-local temporary tables are only visible to the statement
        // currently executing on this thread.
        sealdb_infoschema::infoschema::apply_thread_temp_tables(&mut is);
        is.with_stats(Arc::clone(&self.stats))
    }

    pub fn storage(&self) -> Arc<dyn Storage> {
        Arc::clone(&self.storage)
    }

    pub fn next_handle(&self, table_id: i64) -> Result<i64> {
        self.next_handle_with_cache(table_id, 1)
    }

    /// Allocate a `_tidb_rowid`, honouring the table's `AUTO_ID_CACHE` batch
    /// size (TiDB `AutoIDAllocator`): a chunk of `step` ids is reserved from the
    /// meta counter and handed out one by one until it is exhausted.
    pub fn next_handle_with_cache(&self, table_id: i64, step: i64) -> Result<i64> {
        let step = step.max(1);
        let mut inner = self.inner.write().expect("domain handle lock");
        if step > 1
            && let Some((next, end, chunk_step)) = inner.handle_chunks.get_mut(&table_id)
            && *chunk_step == step
            && *next <= *end
        {
            let id = *next;
            *next += 1;
            return Ok(id);
        }
        let (first, last) = inner.meta.alloc_handle_batch(table_id, step)?;
        inner
            .handle_chunks
            .insert(table_id, (first + 1, last, step));
        if !inner.defer_persist {
            persist_meta(self.storage.as_ref(), &mut inner.meta)?;
        }
        Ok(first)
    }

    /// Allocate the next value for a table's `AUTO_INCREMENT` column.
    pub fn next_auto_id(&self, table_id: i64) -> Result<i128> {
        self.next_auto_id_with_cache(table_id, DEFAULT_AUTO_ID_STEP, 1, 1)
    }

    /// `AUTO_INCREMENT` allocation with a TiDB `AUTO_ID_CACHE` batch size,
    /// honouring `@@auto_increment_increment` / `@@auto_increment_offset`.
    /// TiDB ignores an offset larger than the increment (MySQL does the same),
    /// so `increment=5, offset=10` hands out `1, 6, 11, …`.
    pub fn next_auto_id_with_cache(
        &self,
        table_id: i64,
        step: i64,
        increment: i64,
        offset: i64,
    ) -> Result<i128> {
        let step = step.max(1);
        let increment = increment.max(1);
        let offset = if offset < 1 || offset > increment {
            1
        } else {
            offset
        };
        let mut inner = self.inner.write().expect("domain handle lock");
        if increment > 1 {
            // A strided sequence cannot share the contiguous chunk cache, so
            // advance the persisted counter one step at a time.
            let id = seek_first_auto_id(inner.meta.peek_auto_id(table_id), increment, offset);
            inner.meta.bump_auto_id(table_id, id)?;
            if !inner.defer_persist {
                persist_meta(self.storage.as_ref(), &mut inner.meta)?;
            }
            return Ok(id);
        }
        if step > 1
            && let Some((next, end, chunk_step)) = inner.auto_id_chunks.get_mut(&table_id)
            && *chunk_step == step
            && *next <= *end
        {
            let id = *next;
            *next += 1;
            return Ok(id);
        }
        let (first, last) = inner.meta.alloc_auto_id_batch(table_id, step)?;
        inner
            .auto_id_chunks
            .insert(table_id, (first + 1, last, step));
        if !inner.defer_persist {
            persist_meta(self.storage.as_ref(), &mut inner.meta)?;
        }
        Ok(first)
    }

    /// Allocate the next hidden `_tidb_rowid` from its own allocator. Only
    /// `AUTO_ID_CACHE=1` tables need this: TiDB keeps a separate
    /// `SinglePointAlloc` per column (the hidden rowid is column `-1`) instead
    /// of the table-wide chunk allocator, so the ids are sequential and ignore
    /// `@@auto_increment_increment` / `@@auto_increment_offset`.
    pub fn next_row_id_point(&self, table_id: i64) -> Result<i128> {
        let mut inner = self.inner.write().expect("domain handle lock");
        let (first, _) = inner.meta.alloc_auto_id_batch_of(table_id, -1, 1)?;
        if !inner.defer_persist {
            persist_meta(self.storage.as_ref(), &mut inner.meta)?;
        }
        Ok(first)
    }

    /// Raise the hidden `_tidb_rowid` allocator after an explicit value was
    /// written (see [`Self::next_row_id_point`]).
    pub fn bump_row_id_point(&self, table_id: i64, value: i128) -> Result<()> {
        let mut inner = self.inner.write().expect("domain handle lock");
        inner.meta.bump_auto_id_of(table_id, -1, value)?;
        if !inner.defer_persist {
            persist_meta(self.storage.as_ref(), &mut inner.meta)?;
        }
        Ok(())
    }

    /// Allocate the next `AUTO_RANDOM` base value. TiDB keeps a dedicated
    /// shard-bit allocator: the base advances honouring `@@auto_increment_increment`
    /// / `@@auto_increment_offset`, while the global high-water mark advances in
    /// cache-sized batches.
    pub fn next_auto_random_id(&self, table_id: i64, increment: i64, offset: i64) -> Result<i64> {
        let increment = increment.max(1);
        let offset = offset.max(1);
        let mut inner = self.inner.write().expect("domain handle lock");
        let (mut cursor, mut end) = inner
            .auto_random_chunks
            .get(&table_id)
            .copied()
            .unwrap_or_else(|| {
                let base = inner.meta.peek_auto_random(table_id);
                (base, base)
            });
        let first = seek_first_auto_id(i128::from(cursor), increment, offset);
        let mut first = i64::try_from(first).unwrap_or(i64::MAX);
        if first > end {
            let base = end.max(inner.meta.peek_auto_random(table_id));
            let new_end = base.saturating_add(DEFAULT_AUTO_ID_STEP).max(first);
            inner.meta.set_auto_random(table_id, new_end);
            cursor = base;
            end = new_end;
            first = i64::try_from(seek_first_auto_id(i128::from(cursor), increment, offset))
                .unwrap_or(i64::MAX);
            if !inner.defer_persist {
                persist_meta(self.storage.as_ref(), &mut inner.meta)?;
            }
        }
        inner.auto_random_chunks.insert(table_id, (first, end));
        Ok(first)
    }

    /// Persisted global high-water mark of the `AUTO_RANDOM` allocator.
    pub fn peek_auto_random(&self, table_id: i64) -> i64 {
        let inner = self.inner.read().expect("domain handle lock");
        inner.meta.peek_auto_random(table_id)
    }

    /// Raise the `AUTO_RANDOM` cursor after an explicitly written value.
    pub fn bump_auto_random(&self, table_id: i64, value: i64) -> Result<()> {
        let mut inner = self.inner.write().expect("domain handle lock");
        inner.auto_random_chunks.remove(&table_id);
        inner.meta.bump_auto_random(table_id, value)?;
        if !inner.defer_persist {
            persist_meta(self.storage.as_ref(), &mut inner.meta)?;
        }
        Ok(())
    }

    /// Last handed-out `AUTO_INCREMENT` value (0 when never allocated), used by
    /// `SHOW CREATE TABLE` to print `AUTO_INCREMENT=<value + 1>`.
    pub fn peek_auto_id(&self, table_id: i64) -> i128 {
        let inner = self.inner.read().expect("domain handle lock");
        inner.meta.peek_auto_id(table_id)
    }

    /// Persisted global high-water mark for `SHOW TABLE … NEXT_ROW_ID`.
    pub fn next_global_auto_id(&self, table_id: i64) -> i64 {
        let inner = self.inner.read().expect("domain handle lock");
        i64::try_from(inner.meta.peek_auto_id(table_id) + 1).unwrap_or(i64::MAX)
    }

    /// Raise the `AUTO_INCREMENT` counter after an explicit user value.
    pub fn bump_auto_id(&self, table_id: i64, value: i128) -> Result<()> {
        let mut inner = self.inner.write().expect("domain handle lock");
        // An explicit id within a reserved chunk only moves the local cursor;
        // beyond it the persisted allocator itself is rebased.
        if let Some((next, end, _)) = inner.auto_id_chunks.get_mut(&table_id)
            && value <= *end
        {
            *next = (*next).max(value + 1);
            return Ok(());
        }
        inner.auto_id_chunks.remove(&table_id);
        inner.meta.bump_auto_id(table_id, value)?;
        if !inner.defer_persist {
            persist_meta(self.storage.as_ref(), &mut inner.meta)?;
        }
        Ok(())
    }

    /// Reset a table's `AUTO_INCREMENT` counter (global temporary tables start
    /// each transaction from 1).
    pub fn reset_auto_id(&self, table_id: i64) -> Result<()> {
        let mut inner = self.inner.write().expect("domain handle lock");
        inner.auto_id_chunks.remove(&table_id);
        inner.auto_random_chunks.remove(&table_id);
        inner.handle_chunks.remove(&table_id);
        inner.meta.reset_auto_id(table_id);
        if !inner.defer_persist {
            persist_meta(self.storage.as_ref(), &mut inner.meta)?;
        }
        Ok(())
    }

    /// Raise the `_tidb_rowid` allocator after an explicitly written handle.
    pub fn bump_handle(&self, table_id: i64, value: i64) -> Result<()> {
        let mut inner = self.inner.write().expect("domain handle lock");
        let consumed = inner
            .handle_chunks
            .remove(&table_id)
            .map(|(next, _, _)| next.saturating_sub(1));
        match consumed {
            // The unspent tail of a cached batch is discarded when an explicit
            // handle rebases the allocator (TiDB `Allocator.Rebase`).
            Some(consumed) => {
                let target = consumed.max(value);
                if target > 0 {
                    inner.meta.rebase_handle(table_id, target)?;
                }
            }
            None => inner.meta.bump_handle(table_id, value)?,
        }
        if !inner.defer_persist {
            persist_meta(self.storage.as_ref(), &mut inner.meta)?;
        }
        Ok(())
    }

    /// Reset a table's `_tidb_rowid` allocator (global temporary tables start
    /// each transaction from 1).
    pub fn reset_handle(&self, table_id: i64) -> Result<()> {
        let mut inner = self.inner.write().expect("domain handle lock");
        inner.handle_chunks.remove(&table_id);
        inner.meta.reset_handle(table_id);
        if !inner.defer_persist {
            persist_meta(self.storage.as_ref(), &mut inner.meta)?;
        }
        Ok(())
    }

    /// Clone Mutator + InfoSchema as they are now, before in-txn DDL.
    pub fn schema_snap(&self) -> SchemaSnap {
        let inner = self.inner.read().expect("domain schema snap lock");
        SchemaSnap {
            meta: inner.meta.clone(),
            infoschema: inner.infoschema.clone(),
            jobs: inner.jobs.clone(),
        }
    }

    /// Apply `stmt`. Autocommit (`persist`) writes meta immediately;
    /// an explicit txn leaves meta in memory until [`persist_schema`].
    pub fn execute_ddl(
        &self,
        stmt: &Statement,
        current_db: &str,
        persist: bool,
        fk_checks: bool,
    ) -> Result<()> {
        let mut inner = self.inner.write().expect("domain ddl lock");
        let snapshot = inner.infoschema.clone();
        // A BDR role (`ADMIN SET BDR ROLE`) refuses DDL that cannot replicate.
        sealdb_ddl::check_bdr_restricted(stmt, &snapshot, current_db, &self.bdr_role())?;
        let id = inner.jobs.iter().map(|job| job.id).max().unwrap_or(0) + 1;
        let mut job = Job::from_stmt(id, stmt, current_db);
        job.query = sealdb_ddl::query_text().unwrap_or_default();
        job.start_time = Some(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0),
        );
        inner.jobs.push(job);
        let result = execute_ddl(
            &mut inner.meta,
            &snapshot,
            stmt,
            current_db,
            self.storage.as_ref(),
            fk_checks,
        );
        if let Some(job) = inner.jobs.last_mut() {
            job.state = if result.is_ok() {
                JobState::Synced
            } else {
                JobState::Cancelled
            };
            job.end_time = Some(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0),
            );
        }
        if let Err(err) = result {
            // Keep any partial mutations (e.g. `DROP SEQUENCE a, missing` drops
            // `a` before reporting `missing`, matching TiDB); persist only the
            // cancelled job alongside the resulting metadata.
            if let Some(job) = inner.jobs.last().cloned() {
                inner.meta.put_ddl_job(&job)?;
                if persist {
                    persist_meta(self.storage.as_ref(), &mut inner.meta)?;
                    inner.defer_persist = false;
                } else {
                    inner.defer_persist = true;
                }
            }
            return Err(err);
        }
        if let Some(job) = inner.jobs.last().cloned() {
            inner.meta.put_ddl_job(&job)?;
        }
        // `ALTER TABLE … AUTO_INCREMENT = n` rebases the allocator: drop the
        // session-local reserved chunk so the next insert starts at `n` instead
        // of continuing from the old cache cursor. The same goes for a new
        // `AUTO_ID_CACHE` batch size.
        if let Statement::AlterTable(alter) = stmt
            && alter.specs.iter().any(|spec| {
                matches!(
                    spec,
                    sealdb_parser::ast::AlterTableSpec::TableOption { name, .. }
                        if name.eq_ignore_ascii_case("AUTO_INCREMENT")
                            || name.eq_ignore_ascii_case("AUTO_ID_CACHE")
                )
            })
        {
            let (schema, table) = alter.table.qualified(current_db);
            let ids: Vec<i64> = snapshot
                .table_by_name(&schema, &table)
                .map(|info| info.physical_ids())
                .unwrap_or_default();
            for id in ids {
                inner.auto_id_chunks.remove(&id);
            }
        }
        for table_id in inner.meta.take_auto_random_resets() {
            inner.auto_random_chunks.remove(&table_id);
        }
        // Sequence DDL rebases or removes the persisted block boundary; drop
        // every reserved block so the next `NEXTVAL` reads the new state.
        if matches!(
            stmt,
            Statement::CreateSequence(_) | Statement::AlterSequence(_) | Statement::DropSequence(_)
        ) {
            inner.sequence_blocks.clear();
        }
        // `TRUNCATE` resets the persisted allocators; drop any reserved
        // session-local chunk too, otherwise the next insert continues from
        // the old cache cursor instead of restarting at 1.
        if let Statement::TruncateTable(truncate) = stmt {
            let (schema, table) = truncate.table.qualified(current_db);
            if !schema.is_empty()
                && let Some(info) = snapshot.table_by_name(&schema, &table)
            {
                for id in info.physical_ids() {
                    inner.auto_id_chunks.remove(&id);
                    inner.handle_chunks.remove(&id);
                    inner.auto_random_chunks.remove(&id);
                }
            }
        }
        // across DROP + CREATE of the same name (pseudo card until ANALYZE).
        if let Statement::DropTable(drop) = stmt {
            for name in &drop.tables {
                let (schema, table) = name.qualified(current_db);
                if !schema.is_empty() {
                    // `LOCK STATS` rows go away with the table (TiDB drops the
                    // `mysql.stats_table_locked` entries in the DDL).
                    let mut ids = Vec::new();
                    if let Some(info) = snapshot.table_by_name(&schema, &table) {
                        ids.push(info.id);
                        if let Some(partition) = info.partition.as_ref() {
                            ids.extend(partition.definitions.iter().map(|def| def.id));
                        }
                    }
                    self.stats.forget_locks(&ids);
                    self.stats.delete(&schema, &table);
                }
            }
        }
        let drop_database = match stmt {
            Statement::DropDatabase(drop) => {
                self.stats.delete_database(&drop.name);
                true
            }
            _ => false,
        };
        inner.infoschema = InfoSchema::from_meta(&inner.meta)?;
        let rewritten = inner.jobs.last().and_then(|job| {
            let part = inner
                .infoschema
                .table_by_name(&job.schema_name, &job.table_name)?
                .partition
                .as_ref()?;
            sealdb_ddl::rewrite_interval_query(&job.query, part)
        });
        if let (Some(query), Some(job)) = (rewritten, inner.jobs.last_mut()) {
            job.query = query;
        }
        if persist {
            persist_meta(self.storage.as_ref(), &mut inner.meta)?;
            inner.defer_persist = false;
        } else {
            inner.defer_persist = true;
        }
        drop(inner);
        if persist && drop_database {
            // Persist the stats shrinkage now: the single `mstats` blob is
            // rewritten on the next ANALYZE/LOAD STATS, and stale entries for a
            // dropped schema would otherwise keep inflating it (eventually past
            // TiKV's raft entry limit).
            self.persist_stats()?;
        }
        Ok(())
    }

    /// Newest-first snapshot for `ADMIN SHOW DDL JOBS`.
    pub fn ddl_jobs(&self) -> Vec<Job> {
        let inner = self.inner.read().expect("domain ddl jobs lock");
        inner.jobs.iter().rev().cloned().collect()
    }

    /// Look up a SEQUENCE by name, with TiDB's error codes.
    fn sequence_table(inner: &Inner, schema: &str, name: &str) -> Result<(i64, TableInfo)> {
        let qualified = format!("{schema}.{name}");
        let db = inner.infoschema.schema_by_name(schema).ok_or_else(|| {
            sealdb_errno::Error::new(
                sealdb_errno::ERR_BAD_DB,
                format!("Unknown database '{schema}'"),
            )
        })?;
        let table = match inner.infoschema.table_by_name(schema, name) {
            Some(table) => table.clone(),
            None => {
                return Err(sealdb_errno::Error::new(
                    sealdb_errno::ERR_UNKNOWN_SEQUENCE,
                    format!("Unknown SEQUENCE: '{qualified}'"),
                ));
            }
        };
        if !table.is_sequence() {
            return Err(sealdb_errno::Error::new(
                sealdb_errno::ERR_WRONG_OBJECT,
                format!("'{qualified}' is not SEQUENCE"),
            ));
        }
        Ok((db.id, table))
    }

    /// Allocate the next value for a SEQUENCE (TiDB `NEXTVAL`). Values are
    /// reserved in `cache_value` blocks; `SequenceInfo::next_value` is the
    /// first value of the next block. TiDB only hands out values on the
    /// `(value - start) % increment == 0` progression, so a rebased cursor
    /// (RESTART WITH / SETVAL) snaps forward to the next valid value.
    pub fn next_sequence_value(&self, schema: &str, name: &str) -> Result<i64> {
        let mut inner = self.inner.write().expect("domain sequence lock");
        let (db_id, table) = Self::sequence_table(&inner, schema, name)?;
        let table_id = table.id;
        if let Some((next, remaining, step)) = inner.sequence_blocks.get(&table_id).copied()
            && remaining > 0
        {
            inner
                .sequence_blocks
                .insert(table_id, (next.saturating_add(step), remaining - 1, step));
            return Ok(next);
        }
        let qualified = format!("{schema}.{name}");
        let mut info = table;
        let seq = info.sequence.as_mut().expect("is_sequence");
        let step = seq.increment;
        let mut base = sequence_seek(seq, i128::from(seq.next_value));
        let in_range = if step > 0 {
            base <= i128::from(seq.max_value)
        } else {
            base >= i128::from(seq.min_value)
        };
        if !in_range {
            if !seq.cycle {
                return Err(sealdb_errno::Error::new(
                    sealdb_errno::ERR_SEQUENCE_RUN_OUT,
                    format!("Sequence '{qualified}' has run out"),
                ));
            }
            base = i128::from(if step > 0 {
                seq.min_value
            } else {
                seq.max_value
            });
        }
        // The cached block never leaves `[min_value, max_value]`.
        let cache = i128::from(if seq.cache { seq.cache_value.max(1) } else { 1 });
        let room = if step > 0 {
            (i128::from(seq.max_value) - base) / i128::from(step) + 1
        } else {
            (i128::from(seq.min_value) - base) / i128::from(step) + 1
        };
        let block = cache.min(room.max(1)).min(i128::from(i64::MAX)) as i64;
        let block = block.max(1);
        seq.next_value = clamp_i128(base + i128::from(step) * i128::from(block));
        inner.sequence_blocks.insert(
            table_id,
            (clamp_i128(base + i128::from(step)), block - 1, step),
        );
        inner.meta.update_table(db_id, &info)?;
        inner.infoschema = InfoSchema::from_meta(&inner.meta)?;
        if !inner.defer_persist {
            persist_meta(self.storage.as_ref(), &mut inner.meta)?;
        }
        Ok(clamp_i128(base))
    }

    /// `SETVAL(seq, value)`: make `value` the sequence's current value; the
    /// next `NEXTVAL` returns the first value on the progression after it
    /// (TiDB resets the cached block). Returns the value handed back to the
    /// caller.
    pub fn set_sequence_value(&self, schema: &str, name: &str, value: i64) -> Result<i64> {
        let mut inner = self.inner.write().expect("domain sequence lock");
        let (db_id, table) = Self::sequence_table(&inner, schema, name)?;
        inner.sequence_blocks.remove(&table.id);
        let mut info = table;
        let seq = info.sequence.as_mut().expect("is_sequence");
        let from = if seq.increment > 0 {
            i128::from(value) + 1
        } else {
            i128::from(value) - 1
        };
        seq.next_value = clamp_i128(sequence_seek(seq, from));
        inner.meta.update_table(db_id, &info)?;
        inner.infoschema = InfoSchema::from_meta(&inner.meta)?;
        if !inner.defer_persist {
            persist_meta(self.storage.as_ref(), &mut inner.meta)?;
        }
        Ok(value)
    }

    /// Validate that `schema.name` names a SEQUENCE (used by `LASTVAL`, which
    /// reads only session state).
    pub fn check_sequence(&self, schema: &str, name: &str) -> Result<()> {
        let inner = self.inner.read().expect("domain sequence lock");
        Self::sequence_table(&inner, schema, name).map(|_| ())
    }

    /// Flush in-memory Mutator after COMMIT of a txn that ran DDL.
    pub fn persist_schema(&self) -> Result<()> {
        let mut inner = self.inner.write().expect("domain persist schema lock");
        persist_meta(self.storage.as_ref(), &mut inner.meta)?;
        inner.defer_persist = false;
        Ok(())
    }

    /// Put Mutator + InfoSchema back as they were before in-txn DDL.
    pub fn restore_schema(&self, snap: SchemaSnap) {
        let mut inner = self.inner.write().expect("domain restore schema lock");
        inner.meta = snap.meta;
        inner.infoschema = snap.infoschema;
        inner.jobs = snap.jobs;
        inner.defer_persist = false;
    }
}

impl TableLockTable {
    fn unlock_session(&mut self, session_id: u64) {
        let Some(keys) = self.by_session.remove(&session_id) else {
            return;
        };
        for key in keys {
            if self
                .held
                .get(&key)
                .is_some_and(|(holder, _)| *holder == session_id)
            {
                self.held.remove(&key);
            }
        }
    }
}

fn load_meta(storage: &dyn Storage) -> Result<Mutator> {
    let mut txn = storage.begin()?;
    let pairs = txn.scan(META_START, META_END)?;
    txn.rollback()?;
    let mut meta = Mutator::new();
    meta.load_encoded(pairs);
    Ok(meta)
}

fn load_privileges(storage: &dyn Storage, privilege: &Manager) -> Result<()> {
    let mut txn = storage.begin()?;
    // One-time migration: a legacy whole-snapshot blob is rewritten as
    // per-account/global keys and removed in the same transaction.
    if let Some(bytes) = txn.get(PRIVILEGE_STORAGE_KEY)? {
        privilege.decode(&bytes)?;
        let entries = privilege.encode_entries()?;
        for (key, value) in &entries {
            txn.set(key, value)?;
        }
        txn.delete(PRIVILEGE_STORAGE_KEY)?;
        txn.commit()?;
        privilege.set_persisted_entries(&entries);
        return Ok(());
    }
    let entries = txn.scan(PRIVILEGE_KEY_PREFIX, &privilege_scan_end())?;
    txn.rollback()?;
    privilege.decode_entries(&entries)?;
    privilege.set_persisted_entries(&entries);
    Ok(())
}

fn load_stats(storage: &dyn Storage, stats: &Handle) -> Result<()> {
    let mut txn = storage.begin()?;
    // One-time migration: a legacy whole-snapshot blob is rewritten as
    // per-table keys and removed in the same transaction.
    if let Some(bytes) = txn.get(STATS_STORAGE_KEY)? {
        stats.decode(&bytes)?;
        let entries = stats.snapshot_table_entries()?;
        for (key, value) in entries {
            txn.set(&key, &value)?;
        }
        txn.delete(STATS_STORAGE_KEY)?;
        txn.commit()?;
        return Ok(());
    }
    let entries = txn.scan(STATS_TABLE_KEY_PREFIX, &stats_table_scan_end())?;
    txn.rollback()?;
    stats.decode_table_entries(&entries)?;
    Ok(())
}

fn persist_meta(storage: &dyn Storage, meta: &mut Mutator) -> Result<()> {
    let _lock = meta_file_lock()?;
    let (removed, puts) = meta.pending_changes();
    let mut txn = storage.begin()?;
    for key in &removed {
        txn.delete(key)?;
    }
    for (key, value) in &puts {
        txn.set(key.as_slice(), value.as_slice())?;
    }
    txn.commit()?;
    meta.commit_changes(&removed, &puts);
    Ok(())
}

#[derive(Debug)]
struct MetaFileLock {
    path: PathBuf,
    /// Serializes persist attempts inside this process, so a pid seen in the
    /// lock file can only be a *previous* process that had the same pid.
    _in_process: std::sync::MutexGuard<'static, ()>,
}

impl Drop for MetaFileLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

static META_PERSIST_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn meta_file_lock() -> Result<MetaFileLock> {
    meta_file_lock_at(&std::env::temp_dir().join("sealdb-meta.lock"))
}

/// Cross-process lock around `persist_meta`. The file records the owner's pid
/// so a lock left behind by a killed run (SIGKILL skips `Drop`) does not wedge
/// every later server on this machine forever.
fn meta_file_lock_at(path: &Path) -> Result<MetaFileLock> {
    let in_process = META_PERSIST_MUTEX
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    for attempt in 0..200 {
        match OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(mut file) => {
                let _ = write!(file, "{}", std::process::id());
                return Ok(MetaFileLock {
                    path: path.to_path_buf(),
                    _in_process: in_process,
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                // Re-check for an abandoned lock about twice per second rather
                // than on every 10ms retry.
                if attempt > 0 && attempt % 50 == 0 && meta_lock_is_stale(path) {
                    let _ = std::fs::remove_file(path);
                    continue;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                return Err(Error::new(ERR_UNKNOWN_ERROR, format!("meta lock: {err}")));
            }
        }
    }
    Err(Error::new(
        ERR_UNKNOWN_ERROR,
        "timed out locking meta persist",
    ))
}

/// A lock file is abandoned when its owner pid is gone. Liveness is checked
/// with `kill -0`; an unparsable file is only abandoned once it is old enough
/// that it cannot be a holder that is still writing its pid.
fn meta_lock_is_stale(path: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    match raw.trim().parse::<u32>() {
        // We hold `META_PERSIST_MUTEX`, so this file predates our process: pids
        // are unique while alive, and this one was recycled after a kill.
        Ok(pid) if pid == std::process::id() => true,
        Ok(pid) => !process_is_alive(pid) || meta_lock_expired(path),
        Err(_) => meta_lock_expired(path),
    }
}

/// A persist never legitimately holds the lock for minutes; past that the
/// owning pid has been recycled by an unrelated long-lived process.
fn meta_lock_expired(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age >= Duration::from_secs(120))
}

#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    // A pid outside `1..=i32::MAX` cannot name a process. Passing it to
    // `kill -0` wraps to a negative pid_t on Linux (`4294967295` -> `-1`),
    // which signals the whole process table and always succeeds.
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    match std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .output()
    {
        Ok(out) if out.status.success() => true,
        // EPERM means the pid exists but is owned by someone else.
        Ok(out) => String::from_utf8_lossy(&out.stderr).contains("permitted"),
        Err(_) => true,
    }
}

#[cfg(not(unix))]
fn process_is_alive(_pid: u32) -> bool {
    true
}

impl Default for Domain {
    fn default() -> Self {
        Self::new()
    }
}

impl Storage for Domain {
    fn begin(&self) -> Result<Box<dyn sealdb_kv::Transaction>> {
        self.storage.begin()
    }

    fn begin_pessimistic(&self) -> Result<Box<dyn sealdb_kv::Transaction>> {
        self.storage.begin_pessimistic()
    }

    /// `SELECT ... AS OF TIMESTAMP`: snapshot at the wall clock's PD TSO.
    fn begin_stale_read(&self, unix_millis: u64) -> Result<Box<dyn sealdb_kv::Transaction>> {
        self.storage.begin_stale_read(unix_millis)
    }

    fn begin_stale_read_at(&self, ts: u64) -> Result<Box<dyn sealdb_kv::Transaction>> {
        self.storage.begin_stale_read_at(ts)
    }
}

#[cfg(test)]
mod meta_lock_tests {
    use super::*;

    fn scratch_lock(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("sealdb-meta-lock-{}-{name}", std::process::id()))
    }

    #[cfg(unix)]
    #[test]
    fn out_of_range_pids_are_not_alive() {
        // `kill -0` wraps values above i32::MAX to negative pids on Linux.
        assert!(!process_is_alive(0));
        assert!(!process_is_alive(u32::MAX));
        assert!(process_is_alive(std::process::id()));
    }

    #[test]
    fn abandoned_lock_is_taken_over() {
        let path = scratch_lock("abandoned");
        // pid 4294967295 never exists; mimics a run killed while holding the lock.
        std::fs::write(&path, "4294967295").expect("seed stale lock");
        let lock = meta_file_lock_at(&path).expect("steal abandoned lock");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap().trim(),
            std::process::id().to_string()
        );
        drop(lock);
        assert!(!path.exists(), "lock file removed on drop");
    }

    #[test]
    fn recycled_own_pid_is_taken_over() {
        let path = scratch_lock("recycled");
        // A killed run left the lock behind and the OS later reused its pid for
        // this process; the in-process mutex proves we are not the holder.
        std::fs::write(&path, std::process::id().to_string()).expect("seed recycled lock");
        let lock = meta_file_lock_at(&path).expect("steal recycled lock");
        drop(lock);
        assert!(!path.exists(), "lock file removed on drop");
    }

    #[test]
    fn live_owner_is_respected() {
        let path = scratch_lock("live");
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .expect("spawn lock owner");
        std::fs::write(&path, child.id().to_string()).expect("seed live lock");
        let err = meta_file_lock_at(&path).expect_err("must not steal a live lock");
        assert!(
            err.message.contains("timed out locking meta persist"),
            "{}",
            err.message
        );
        let _ = child.kill();
        let _ = child.wait();
        std::fs::remove_file(&path).ok();
    }
}

#[cfg(test)]
mod privilege_persistence_tests {
    use super::*;
    use sealdb_parser::Parser;
    use sealdb_parser::ast::{Statement, UserIdentity};
    use sealdb_privilege::PasswordPolicy;

    fn create_user(domain: &Domain, sql: &str) {
        let parser = Parser::new();
        match parser.parse_one_stmt(sql).unwrap() {
            Statement::CreateUser(stmt) => domain
                .privilege()
                .create_user(&stmt, PasswordPolicy::default())
                .unwrap(),
            _ => panic!("expected CREATE USER: {sql}"),
        }
    }

    #[test]
    fn privilege_persist_per_account_and_migrate_legacy_blob() {
        let storage: Arc<dyn Storage> = Arc::new(MemStorage::new());
        let legacy = Manager::with_grant_table();
        let parser = Parser::new();
        match parser
            .parse_one_stmt("CREATE USER 'alice'@'%' IDENTIFIED BY 'pw'")
            .unwrap()
        {
            Statement::CreateUser(stmt) => legacy
                .create_user(&stmt, PasswordPolicy::default())
                .unwrap(),
            _ => panic!("expected CREATE USER"),
        }
        match parser.parse_one_stmt("CREATE ROLE r1").unwrap() {
            Statement::CreateRole(stmt) => legacy.create_role(&stmt).unwrap(),
            _ => panic!("expected CREATE ROLE"),
        }
        let raw = legacy.encode().unwrap();
        {
            let mut txn = storage.begin().unwrap();
            txn.set(PRIVILEGE_STORAGE_KEY, &raw).unwrap();
            txn.commit().unwrap();
        }

        // Legacy blob is rewritten as per-account/global keys and removed.
        let domain = Domain::with_storage_and_grant_table(Arc::clone(&storage)).unwrap();
        let alice = UserIdentity::new("alice", "%");
        let r1 = UserIdentity::new("r1", "%");
        assert!(domain.privilege().user_exists(&alice));
        assert!(domain.privilege().role_exists(&r1));
        let before: HashMap<Vec<u8>, Vec<u8>> = {
            let mut txn = storage.begin().unwrap();
            assert!(txn.get(PRIVILEGE_STORAGE_KEY).unwrap().is_none());
            let entries = txn
                .scan(PRIVILEGE_KEY_PREFIX, &privilege_scan_end())
                .unwrap();
            txn.rollback().unwrap();
            entries.into_iter().collect()
        };
        assert!(before.len() >= 3, "global + root + alice keys");

        // Creating one account only writes that account's key.
        create_user(&domain, "CREATE USER 'bob'@'localhost'");
        domain.persist_privileges().unwrap();
        let after: HashMap<Vec<u8>, Vec<u8>> = {
            let mut txn = storage.begin().unwrap();
            let entries = txn
                .scan(PRIVILEGE_KEY_PREFIX, &privilege_scan_end())
                .unwrap();
            txn.rollback().unwrap();
            entries.into_iter().collect()
        };
        assert_eq!(after.len(), before.len() + 1);
        for (key, value) in &before {
            assert_eq!(after.get(key), Some(value), "untouched record rewritten");
        }

        let reloaded = Domain::with_storage_and_grant_table(Arc::clone(&storage)).unwrap();
        assert!(reloaded.privilege().user_exists(&alice));
        assert!(reloaded.privilege().role_exists(&r1));
        assert!(
            reloaded
                .privilege()
                .user_exists(&UserIdentity::new("bob", "localhost"))
        );
    }
}

#[cfg(test)]
mod stats_persistence_tests {
    use super::*;
    use sealdb_statistics::{Table, stats_table_key};

    #[test]
    fn stats_persist_per_table_and_migrate_legacy_blob() {
        let storage: Arc<dyn Storage> = Arc::new(MemStorage::new());
        let legacy = Handle::new();
        let t1 = Table {
            count: 9,
            ..Default::default()
        };
        legacy.update("db1", "t1", t1);
        let bytes = legacy.encode().unwrap();
        {
            let mut txn = storage.begin().unwrap();
            txn.set(STATS_STORAGE_KEY, &bytes).unwrap();
            txn.commit().unwrap();
        }

        // Legacy blob is migrated to per-table keys and removed on load.
        let domain = Domain::with_storage(Arc::clone(&storage)).unwrap();
        assert_eq!(domain.stats().table("db1", "t1").unwrap().count, 9);
        {
            let mut txn = storage.begin().unwrap();
            assert!(txn.get(STATS_STORAGE_KEY).unwrap().is_none());
            assert!(txn.get(&stats_table_key("db1", "t1")).unwrap().is_some());
            txn.rollback().unwrap();
        }

        // Incremental writes only touch changed tables; reload sees them.
        let t2 = Table {
            count: 4,
            ..Default::default()
        };
        domain.stats().update("db1", "t2", t2);
        domain.persist_stats().unwrap();
        let reloaded = Domain::with_storage(Arc::clone(&storage)).unwrap();
        assert_eq!(reloaded.stats().table("db1", "t1").unwrap().count, 9);
        assert_eq!(reloaded.stats().table("db1", "t2").unwrap().count, 4);

        // Deleting a table removes its per-table key on the next persist.
        reloaded.stats().delete("db1", "t2");
        reloaded.persist_stats().unwrap();
        let mut txn = storage.begin().unwrap();
        assert!(txn.get(&stats_table_key("db1", "t2")).unwrap().is_none());
        assert!(txn.get(&stats_table_key("db1", "t1")).unwrap().is_some());
        txn.rollback().unwrap();
        let again = Domain::with_storage(Arc::clone(&storage)).unwrap();
        assert!(again.stats().table("db1", "t2").is_none());
        assert_eq!(again.stats().table("db1", "t1").unwrap().count, 9);
    }
}

#[cfg(test)]
mod ddl_job_history_tests {
    use super::*;

    #[test]
    fn ddl_job_history_persists_across_restart_and_rollback() {
        let storage: Arc<dyn Storage> = Arc::new(MemStorage::new());
        let parser = sealdb_parser::Parser::new();
        let domain = Domain::with_storage(Arc::clone(&storage)).unwrap();
        let create_db = parser.parse_one_stmt("CREATE DATABASE db_job").unwrap();
        domain.execute_ddl(&create_db, "test", true, true).unwrap();
        let created = domain.ddl_jobs();
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].id, 1);
        assert_eq!(created[0].tp, "create schema");
        assert_eq!(created[0].state, JobState::Synced);

        let reloaded = Domain::with_storage(Arc::clone(&storage)).unwrap();
        let restored = reloaded.ddl_jobs();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].id, 1);
        assert_eq!(restored[0].schema_name, "db_job");

        let snap = reloaded.schema_snap();
        let create_table = parser
            .parse_one_stmt("CREATE TABLE db_job.t (id INT)")
            .unwrap();
        reloaded
            .execute_ddl(&create_table, "test", false, true)
            .unwrap();
        assert_eq!(reloaded.ddl_jobs().len(), 2);
        reloaded.restore_schema(snap);
        assert_eq!(reloaded.ddl_jobs().len(), 1);

        reloaded
            .execute_ddl(&create_table, "test", true, true)
            .unwrap();
        let next = reloaded.ddl_jobs();
        assert_eq!(next[0].id, 2);
        assert_eq!(next[0].tp, "create table");

        let again = Domain::with_storage(Arc::clone(&storage)).unwrap();
        assert_eq!(again.ddl_jobs()[0].id, 2);
    }

    #[test]
    fn failed_ddl_job_persists_and_reloads() {
        let storage: Arc<dyn Storage> = Arc::new(MemStorage::new());
        let parser = sealdb_parser::Parser::new();
        let domain = Domain::with_storage(Arc::clone(&storage)).unwrap();
        let create_db = parser.parse_one_stmt("CREATE DATABASE db_ok").unwrap();
        domain.execute_ddl(&create_db, "test", true, true).unwrap();

        let create_table = parser
            .parse_one_stmt("CREATE TABLE missing_db.t (id INT)")
            .unwrap();
        let err = domain
            .execute_ddl(&create_table, "test", true, true)
            .expect_err("missing database must fail");
        assert!(err.message.contains("Unknown database"), "{}", err.message);

        let jobs = domain.ddl_jobs();
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].id, 2);
        assert_eq!(jobs[0].state, JobState::Cancelled);
        assert!(jobs[0].end_time.is_some());
        assert!(domain.infoschema().schema_by_name("missing_db").is_none());

        let reloaded = Domain::with_storage(Arc::clone(&storage)).unwrap();
        let restored = reloaded.ddl_jobs();
        assert_eq!(restored.len(), 2);
        assert_eq!(restored[0].id, 2);
        assert_eq!(restored[0].state, JobState::Cancelled);
        assert!(restored[0].end_time.is_some());
        assert!(reloaded.infoschema().schema_by_name("db_ok").is_some());
        assert!(reloaded.infoschema().schema_by_name("missing_db").is_none());
    }
}

#[cfg(test)]
mod inner_rwlock_tests {
    use super::*;

    #[test]
    fn concurrent_infoschema_reads_and_ddl_complete() {
        let domain = Arc::new(Domain::new());
        std::thread::scope(|scope| {
            let readers: Vec<_> = (0..4)
                .map(|_| {
                    let domain = Arc::clone(&domain);
                    scope.spawn(move || {
                        for _ in 0..200 {
                            let _ = domain.infoschema();
                        }
                    })
                })
                .collect();
            let writer = {
                let domain = Arc::clone(&domain);
                scope.spawn(move || {
                    let parser = sealdb_parser::Parser::new();
                    let stmt = parser
                        .parse_one_stmt("CREATE DATABASE db_concurrent")
                        .unwrap();
                    domain.execute_ddl(&stmt, "test", true, true).unwrap();
                })
            };
            for reader in readers {
                reader.join().unwrap();
            }
            writer.join().unwrap();
        });
        let is = domain.infoschema();
        assert!(is.schema_by_name("db_concurrent").is_some());
        assert_eq!(domain.ddl_jobs().len(), 1);
    }
}
