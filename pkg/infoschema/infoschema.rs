use sealdb_errno::Result;
use sealdb_meta::{DBInfo, Mutator, TableInfo};
use std::cell::RefCell;
use std::collections::HashMap;

thread_local! {
    /// Session-local temporary tables of the statement currently executing on
    /// this thread, keyed by their real schema and table name. Sessions are
    /// pinned to a thread for the duration of a statement, so executors that
    /// rebuild an `InfoSchema` from the domain still resolve temporary table
    /// shadowing without rewriting table references.
    static THREAD_TEMP_TABLES: RefCell<HashMap<(String, String), TableInfo>> =
        RefCell::new(HashMap::new());
    /// Global temporary tables of the executing statement, keyed by their real
    /// schema and name. Unlike local temporary tables they show up in
    /// `information_schema` (TiDB `TemporaryTableType == GlobalTemporary`),
    /// while their rows stay session-private.
    static THREAD_GLOBAL_TEMP_TABLES: RefCell<HashMap<(String, String), TableInfo>> =
        RefCell::new(HashMap::new());
}

/// Publish the executing session's temporary tables for `Domain::infoschema`.
pub fn set_thread_temp_tables(tables: HashMap<(String, String), TableInfo>) {
    THREAD_TEMP_TABLES.with(|slot| *slot.borrow_mut() = tables);
}

/// Publish the executing session's global temporary tables under their real
/// schema so catalog listings show them.
pub fn set_thread_global_temp_tables(tables: HashMap<(String, String), TableInfo>) {
    THREAD_GLOBAL_TEMP_TABLES.with(|slot| *slot.borrow_mut() = tables);
}

pub fn clear_thread_temp_tables() {
    THREAD_TEMP_TABLES.with(|slot| slot.borrow_mut().clear());
    THREAD_GLOBAL_TEMP_TABLES.with(|slot| slot.borrow_mut().clear());
}

/// One row of `information_schema.processlist`: the session currently running a
/// statement on this thread. Sessions are pinned to a thread per statement, so a
/// thread-local snapshot mirrors TiDB's `ShowProcessList` for the single
/// connection the test harness uses.
#[derive(Clone, Debug, Default)]
pub struct ProcessInfo {
    pub id: u64,
    pub user: String,
    pub host: String,
    pub db: String,
    pub command: String,
    pub time: i64,
    pub state: String,
    pub info: String,
    pub resource_group: String,
}

thread_local! {
    static THREAD_PROCESS: RefCell<Option<ProcessInfo>> = const { RefCell::new(None) };
}

/// Publish the executing session's processlist row for `virtual_rows`.
pub fn set_thread_process(info: ProcessInfo) {
    THREAD_PROCESS.with(|slot| *slot.borrow_mut() = Some(info));
}

pub fn clear_thread_process() {
    THREAD_PROCESS.with(|slot| *slot.borrow_mut() = None);
}

pub fn thread_process() -> Option<ProcessInfo> {
    THREAD_PROCESS.with(|slot| slot.borrow().clone())
}

/// One row of `information_schema.ddl_jobs` (`ADMIN SHOW DDL JOBS` shape).
#[derive(Clone, Debug)]
pub struct DdlJobInfo {
    pub id: i64,
    pub db_name: String,
    pub table_name: String,
    pub job_type: String,
    pub schema_state: String,
    pub state: String,
    pub query: String,
    pub start_time: Option<i64>,
    pub end_time: Option<i64>,
}

thread_local! {
    /// DDL jobs visible to the statement currently executing on this thread.
    static THREAD_DDL_JOBS: RefCell<Vec<DdlJobInfo>> = const { RefCell::new(Vec::new()) };
    /// Whether `profiling` is ON for the statement executing on this thread.
    static THREAD_PROFILING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// `SESSION_VARIABLES` / `GLOBAL_VARIABLES` rows published by the session
    /// executing on this thread (TiDB reads the live session sysvar table).
    static THREAD_SESSION_VARIABLES: RefCell<Vec<(String, String)>> =
        const { RefCell::new(Vec::new()) };
    static THREAD_GLOBAL_VARIABLES: RefCell<Vec<(String, String)>> =
        const { RefCell::new(Vec::new()) };
    /// Explicit session override of `default_collation_for_utf8mb4`.
    static THREAD_UTF8MB4_DEFAULT_COLLATION: RefCell<Option<String>> =
        const { RefCell::new(None) };
    /// `tidb_isolation_read_engines` of the statement executing on this thread:
    /// stored table scans reject engines that cannot serve the table (1815).
    static THREAD_ISOLATION_READ_ENGINES: RefCell<Option<String>> =
        const { RefCell::new(None) };
}

pub fn set_thread_utf8mb4_default_collation(value: Option<String>) {
    THREAD_UTF8MB4_DEFAULT_COLLATION.with(|slot| *slot.borrow_mut() = value);
}

pub fn thread_utf8mb4_default_collation() -> Option<String> {
    THREAD_UTF8MB4_DEFAULT_COLLATION.with(|slot| slot.borrow().clone())
}

/// Publish the executing session's `tidb_isolation_read_engines` value so
/// table-scan builders can enforce the 1815 engine check without resolving the
/// whole sysvar table.
pub fn set_thread_isolation_read_engines(value: Option<String>) {
    THREAD_ISOLATION_READ_ENGINES.with(|slot| *slot.borrow_mut() = value);
}

pub fn clear_thread_isolation_read_engines() {
    THREAD_ISOLATION_READ_ENGINES.with(|slot| *slot.borrow_mut() = None);
}

pub fn thread_isolation_read_engines() -> Option<String> {
    THREAD_ISOLATION_READ_ENGINES.with(|slot| slot.borrow().clone())
}

/// Publish the executing session's sysvar rows for
/// `SESSION_VARIABLES` / `GLOBAL_VARIABLES` (and `mysql.global_variables`).
pub fn set_thread_variables(session: Vec<(String, String)>, global: Vec<(String, String)>) {
    THREAD_SESSION_VARIABLES.with(|slot| *slot.borrow_mut() = session);
    THREAD_GLOBAL_VARIABLES.with(|slot| *slot.borrow_mut() = global);
}

pub fn clear_thread_variables() {
    THREAD_SESSION_VARIABLES.with(|slot| slot.borrow_mut().clear());
    THREAD_GLOBAL_VARIABLES.with(|slot| slot.borrow_mut().clear());
}

pub fn thread_session_variables() -> Vec<(String, String)> {
    THREAD_SESSION_VARIABLES.with(|slot| slot.borrow().clone())
}

pub fn thread_global_variables() -> Vec<(String, String)> {
    THREAD_GLOBAL_VARIABLES.with(|slot| slot.borrow().clone())
}

/// Publish the executing session's `profiling` sysvar value for
/// `information_schema.profiling`.
pub fn set_thread_profiling(on: bool) {
    THREAD_PROFILING.with(|slot| slot.set(on));
}

pub fn clear_thread_profiling() {
    THREAD_PROFILING.with(|slot| slot.set(false));
}

pub fn thread_profiling() -> bool {
    THREAD_PROFILING.with(|slot| slot.get())
}

/// Publish the domain's DDL jobs for `information_schema.ddl_jobs`.
pub fn set_thread_ddl_jobs(jobs: Vec<DdlJobInfo>) {
    THREAD_DDL_JOBS.with(|slot| *slot.borrow_mut() = jobs);
}

pub fn clear_thread_ddl_jobs() {
    THREAD_DDL_JOBS.with(|slot| slot.borrow_mut().clear());
}

pub fn thread_ddl_jobs() -> Vec<DdlJobInfo> {
    THREAD_DDL_JOBS.with(|slot| slot.borrow().clone())
}

/// Merge this thread's session-local temporary tables into `is`.
pub fn apply_thread_temp_tables(is: &mut InfoSchema) {
    THREAD_TEMP_TABLES.with(|slot| {
        let slot = slot.borrow();
        if slot.is_empty() {
            return;
        }
        for (key, info) in slot.iter() {
            is.temp_tables.insert(key.clone(), info.clone());
        }
    });
    THREAD_GLOBAL_TEMP_TABLES.with(|slot| {
        let slot = slot.borrow();
        for (key, info) in slot.iter() {
            is.global_temp_tables.insert(key.clone(), info.clone());
        }
    });
}

#[derive(Clone, Debug, Default)]
pub struct InfoSchema {
    dbs: HashMap<String, DBInfo>,
    tables: HashMap<(String, String), TableInfo>,
    /// Session-local temporary tables, keyed by their real schema and table
    /// name. They shadow same-named entries in `tables` without appearing in
    /// `dbs` / `tables`, so catalog listings (`SHOW DATABASES` /
    /// `information_schema.schemata`) stay unchanged.
    temp_tables: HashMap<(String, String), TableInfo>,
    /// Global temporary tables keyed by their real schema and name. TiDB keeps
    /// them in the catalog (they are visible to every session through
    /// `information_schema`), but their rows belong to the creating session.
    global_temp_tables: HashMap<(String, String), TableInfo>,
    /// `mysql.stats_meta` / `mysql.stats_histograms` equivalent, attached by
    /// `Domain::infoschema()` so `information_schema.tables` / `PARTITIONS` can
    /// report `TABLE_ROWS` / `DATA_LENGTH` / `INDEX_LENGTH`.
    stats: Option<std::sync::Arc<sealdb_statistics::handle::Handle>>,
    schema_version: i64,
}

impl InfoSchema {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn from_meta(meta: &Mutator) -> Result<Self> {
        let mut is = Self {
            dbs: HashMap::new(),
            tables: HashMap::new(),
            temp_tables: HashMap::new(),
            global_temp_tables: HashMap::new(),
            stats: None,
            schema_version: meta.get_schema_version()?,
        };
        for db in meta.list_databases()? {
            let db_l = db.name.l().to_string();
            for table in meta.list_tables(db.id)? {
                is.tables
                    .insert((db_l.clone(), table.name.l().to_string()), table);
            }
            is.dbs.insert(db_l, db);
        }
        // `INFORMATION_SCHEMA` is a virtual schema, but `USE information_schema`
        // resolves it through the catalog; `schemata` / `SHOW DATABASES` skip
        // their synthetic row when it is already present.
        const INFO_SCHEMA_DB_ID: i64 = 1 << 62 | 1;
        is.dbs
            .entry("information_schema".to_string())
            .or_insert_with(|| sealdb_meta::DBInfo::new(INFO_SCHEMA_DB_ID, "INFORMATION_SCHEMA"));
        Ok(is)
    }

    /// Attach the domain statistics handle (TiDB infoschema holds
    /// `TableStats`); `information_schema.tables` reads row/data/index lengths
    /// from it.
    pub fn with_stats(mut self, stats: std::sync::Arc<sealdb_statistics::handle::Handle>) -> Self {
        self.stats = Some(stats);
        self
    }

    pub fn stats(&self) -> Option<&sealdb_statistics::handle::Handle> {
        self.stats.as_deref()
    }

    pub fn schema_meta_version(&self) -> i64 {
        self.schema_version
    }

    pub fn schema_by_name(&self, name: &str) -> Option<&DBInfo> {
        self.dbs.get(&name.to_ascii_lowercase())
    }

    pub fn table_by_name(&self, schema: &str, table: &str) -> Option<&TableInfo> {
        let key = (schema.to_ascii_lowercase(), table.to_ascii_lowercase());
        self.temp_tables.get(&key).or_else(|| self.tables.get(&key))
    }

    /// Look up a permanent catalog table, ignoring session-local temporary
    /// tables. Views resolve their bodies against the permanent catalog even
    /// while a temporary table shadows one of the referenced names.
    pub fn permanent_table_by_name(&self, schema: &str, table: &str) -> Option<&TableInfo> {
        let key = (schema.to_ascii_lowercase(), table.to_ascii_lowercase());
        self.tables.get(&key)
    }

    /// Whether a session-local temporary table shadows `schema.table`.
    pub fn is_temp_table(&self, schema: &str, table: &str) -> bool {
        let key = (schema.to_ascii_lowercase(), table.to_ascii_lowercase());
        self.temp_tables.contains_key(&key)
    }

    /// Copy of this schema with every session temporary table hidden. View
    /// bodies are planned against this view so shadowed permanent base tables
    /// keep resolving to the catalog entries.
    pub fn without_temp_tables(mut self) -> Self {
        self.temp_tables.clear();
        self.global_temp_tables.clear();
        self
    }

    /// Register a session-local temporary table under its real schema and name.
    pub fn insert_temp_table(&mut self, schema: &str, info: TableInfo) {
        self.temp_tables.insert(
            (schema.to_ascii_lowercase(), info.name.l().to_string()),
            info,
        );
    }

    /// Every `(schema, table)` the catalog lists for `information_schema`,
    /// including global temporary tables (TiDB keeps those in the schema).
    pub fn listing_tables(&self) -> Vec<(&str, &TableInfo)> {
        // TiDB reports schema names as written (`db.Name.O`), not folded, so
        // resolve the query key back to the catalog entry before listing.
        let mut out: Vec<(&str, &TableInfo)> = self
            .tables
            .iter()
            .map(|((db, _), table)| (self.display_schema_name(db), table))
            .collect();
        for ((db, _), table) in &self.global_temp_tables {
            if !self
                .tables
                .contains_key(&(db.clone(), table.name.l().to_string()))
            {
                out.push((self.display_schema_name(db), table));
            }
        }
        out.sort_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.name.l().cmp(b.1.name.l())));
        out
    }

    /// TiDB reports schema names as written (`db.Name.O`), not folded.
    fn display_schema_name<'a>(&'a self, db: &'a str) -> &'a str {
        self.dbs.get(db).map(|info| info.name.o()).unwrap_or(db)
    }

    pub fn all_schemas(&self) -> Vec<&DBInfo> {
        let mut dbs: Vec<_> = self.dbs.values().collect();
        dbs.sort_by(|a, b| a.name.l().cmp(b.name.l()));
        dbs
    }

    pub fn schema_tables(&self, schema: &str) -> Vec<&TableInfo> {
        let schema_l = schema.to_ascii_lowercase();
        let mut tables: Vec<_> = self
            .tables
            .iter()
            .filter_map(|((db, _), table)| (db == &schema_l).then_some(table))
            .collect();
        tables.sort_by(|a, b| a.name.l().cmp(b.name.l()));
        tables
    }
}

#[cfg(test)]
mod tests {
    use super::InfoSchema;
    use sealdb_meta::TableInfo;

    #[test]
    fn temp_table_shadows_permanent_under_real_schema() {
        let mut is = InfoSchema::empty();
        is.tables.insert(
            ("db".to_string(), "t".to_string()),
            TableInfo::new(1, "t", Vec::new()),
        );
        let mut temp = TableInfo::new(2, "t", Vec::new());
        temp.temporary = true;
        is.insert_temp_table("db", temp);
        let mut other = TableInfo::new(3, "t", Vec::new());
        other.temporary = true;
        is.insert_temp_table("db2", other);

        let resolved = is.table_by_name("DB", "T").expect("shadowing temp table");
        assert_eq!(resolved.id, 2);
        assert!(resolved.temporary);
        assert_eq!(is.table_by_name("db2", "t").map(|t| t.id), Some(3));
        assert_eq!(is.permanent_table_by_name("db", "t").map(|t| t.id), Some(1));
        assert!(is.is_temp_table("db", "t"));
        assert!(!is.is_temp_table("db", "missing"));
        // Local temporary tables stay out of catalog listings.
        assert_eq!(is.listing_tables().len(), 1);
        assert_eq!(is.schema_tables("db").len(), 1);
        assert!(!is.schema_tables("db").iter().any(|t| t.temporary));
    }
}
