//! TiDB bootstrap DDL for the `mysql` system schema.
//!
//! TiDB creates the `mysql` database and its system tables while bootstrapping
//! a cluster (`session/bootstrap.go`): the grant tables (`user`,
//! `global_priv`, `global_grants`, `db`, …) are real InnoDB tables, so the
//! planner resolves them like any other table and their `i_user` indexes drive
//! `EXPLAIN` (e.g. `select * from mysql.user where user = 'xxx'` is an
//! `IndexLookUp`). SealDB mirrors that bootstrap so `mysql.*` queries plan the
//! same way instead of falling back to an unknown-table scan.

use crate::create_table::build_table_info;
use sealdb_errno::{Error, Result};
use sealdb_meta::{DBInfo, Mutator};
use sealdb_parser::ast::Statement;
use sealdb_parser::parser::Parser;

/// System schema name (lowercase, like TiDB's `mysql.SchemaName`).
pub const MYSQL_SCHEMA: &str = "mysql";
/// TiDB's default scratch schema.
pub const TEST_SCHEMA: &str = "test";

/// TiDB grant tables that `EXPLAIN` / privilege checks see. Each entry is one
/// `CREATE TABLE` with its `i_user` index inline; TiDB adds that index with a
/// follow-up `CREATE INDEX`, which lands as index id 2 here.
const SYSTEM_TABLES: &[&str] = &[
    // TiDB `mysql.user` (MySQL 5.7 columns + TiDB role/password columns).
    "CREATE TABLE user (\n\
        Host CHAR(255) NOT NULL DEFAULT '',\n\
        User CHAR(32) NOT NULL DEFAULT '',\n\
        authentication_string TEXT,\n\
        plugin CHAR(64) NOT NULL DEFAULT 'mysql_native_password',\n\
        Select_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Insert_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Update_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Delete_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Create_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Drop_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Process_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Grant_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        References_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Index_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Alter_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Show_db_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Super_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Create_tmp_table_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Lock_tables_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Execute_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Create_view_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Show_view_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Create_routine_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Alter_routine_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Create_user_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Event_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Trigger_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Create_tablespace_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        ssl_type ENUM('','ANY','X509','SPECIFIED') NOT NULL DEFAULT '',\n\
        ssl_cipher BLOB NOT NULL,\n\
        x509_issuer BLOB NOT NULL,\n\
        x509_subject BLOB NOT NULL,\n\
        max_questions INT(11) UNSIGNED NOT NULL DEFAULT 0,\n\
        max_updates INT(11) UNSIGNED NOT NULL DEFAULT 0,\n\
        max_connections INT(11) UNSIGNED NOT NULL DEFAULT 0,\n\
        max_user_connections INT(11) UNSIGNED NOT NULL DEFAULT 0,\n\
        password_expired ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        password_last_changed TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,\n\
        password_lifetime SMALLINT(5) UNSIGNED DEFAULT NULL,\n\
        account_locked ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Create_role_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Drop_role_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Password_reuse_history SMALLINT(5) UNSIGNED DEFAULT NULL,\n\
        Password_reuse_time SMALLINT(5) UNSIGNED DEFAULT NULL,\n\
        Password_require_current ENUM('N','Y') DEFAULT NULL,\n\
        User_attributes JSON DEFAULT NULL,\n\
        PRIMARY KEY (Host, User),\n\
        KEY i_user (User)\n\
    )",
    // TiDB `mysql.password_history`: one row per retained account password.
    // SealDB materializes the rows from the privilege manager (virtual).
    "CREATE TABLE password_history (\n\
        Host CHAR(255) NOT NULL DEFAULT '',\n\
        User CHAR(32) NOT NULL DEFAULT '',\n\
        Password_timestamp TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,\n\
        Password TEXT,\n\
        PRIMARY KEY (Host, User, Password_timestamp),\n\
        KEY i_user (User)\n\
    )",
    // TiDB `mysql.global_priv`: the JSON grant snapshot for each account.
    "CREATE TABLE global_priv (\n\
        Host CHAR(255) NOT NULL DEFAULT '',\n\
        User CHAR(32) NOT NULL DEFAULT '',\n\
        Priv JSON NOT NULL,\n\
        PRIMARY KEY (Host, User),\n\
        KEY i_user (User)\n\
    )",
    // TiDB `mysql.global_grants`: dynamic privileges per account.
    "CREATE TABLE global_grants (\n\
        USER CHAR(32) NOT NULL DEFAULT '',\n\
        HOST CHAR(255) NOT NULL DEFAULT '',\n\
        PRIV CHAR(32) NOT NULL DEFAULT '',\n\
        WITH_GRANT_OPTION ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        PRIMARY KEY (USER, HOST, PRIV),\n\
        KEY i_user (USER)\n\
    )",
    // TiDB `mysql.db`: database-level grant rows.
    "CREATE TABLE db (\n\
        Host CHAR(255) NOT NULL DEFAULT '',\n\
        DB CHAR(64) NOT NULL DEFAULT '',\n\
        User CHAR(32) NOT NULL DEFAULT '',\n\
        Select_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Insert_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Update_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Delete_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Create_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Drop_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Grant_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        References_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Index_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Alter_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Create_tmp_table_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Lock_tables_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Create_view_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Show_view_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Create_routine_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Alter_routine_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Execute_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Event_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        Trigger_priv ENUM('N','Y') NOT NULL DEFAULT 'N',\n\
        PRIMARY KEY (Host, DB, User),\n\
        KEY i_user (User)\n\
    )",
    // TiDB `mysql.tables_priv`: table-level grant rows.
    "CREATE TABLE tables_priv (\n\
        Host CHAR(255) NOT NULL DEFAULT '',\n\
        DB CHAR(64) NOT NULL DEFAULT '',\n\
        User CHAR(32) NOT NULL DEFAULT '',\n\
        Table_name CHAR(64) NOT NULL DEFAULT '',\n\
        Grantor CHAR(255) NOT NULL DEFAULT '',\n\
        Timestamp TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,\n\
        Table_priv SET('Select','Insert','Update','Delete','Create','Drop','Grant','References','Index','Alter','Create View','Show view','Trigger') NOT NULL DEFAULT '',\n\
        Column_priv SET('Select','Insert','Update','References') NOT NULL DEFAULT '',\n\
        PRIMARY KEY (Host, DB, User, Table_name),\n\
        KEY i_user (User)\n\
    )",
    // TiDB `mysql.columns_priv`: column-level grant rows.
    "CREATE TABLE columns_priv (\n\
        Host CHAR(255) NOT NULL DEFAULT '',\n\
        DB CHAR(64) NOT NULL DEFAULT '',\n\
        User CHAR(32) NOT NULL DEFAULT '',\n\
        Table_name CHAR(64) NOT NULL DEFAULT '',\n\
        Column_name CHAR(64) NOT NULL DEFAULT '',\n\
        Timestamp TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,\n\
        Column_priv SET('Select','Insert','Update','References') NOT NULL DEFAULT '',\n\
        PRIMARY KEY (Host, DB, User, Table_name, Column_name),\n\
        KEY i_user (User)\n\
    )",
    // TiDB `mysql.role_edges`: role-to-account grant edges.
    "CREATE TABLE role_edges (\n\
        FROM_HOST CHAR(255) NOT NULL DEFAULT '',\n\
        FROM_USER CHAR(32) NOT NULL DEFAULT '',\n\
        TO_HOST CHAR(255) NOT NULL DEFAULT '',\n\
        TO_USER CHAR(32) NOT NULL DEFAULT '',\n\
        PRIMARY KEY (FROM_HOST, FROM_USER, TO_HOST, TO_USER)\n\
    )",
    // TiDB `mysql.default_roles`: roles active by default at login.
    "CREATE TABLE default_roles (\n\
        HOST CHAR(255) NOT NULL DEFAULT '',\n\
        USER CHAR(32) NOT NULL DEFAULT '',\n\
        DEFAULT_ROLE_HOST CHAR(255) NOT NULL DEFAULT '%',\n\
        DEFAULT_ROLE_USER CHAR(32) NOT NULL DEFAULT '',\n\
        PRIMARY KEY (HOST, USER, DEFAULT_ROLE_HOST, DEFAULT_ROLE_USER)\n\
    )",
    // TiDB `mysql.tidb`: cluster-level key/value settings (GC safe point, …).
    "CREATE TABLE tidb (\n\
        VARIABLE_NAME VARCHAR(64) NOT NULL PRIMARY KEY,\n\
        VARIABLE_VALUE VARCHAR(1024) NOT NULL,\n\
        COMMENT VARCHAR(1024)\n\
    )",
    // TiDB `mysql.expr_pushdown_blacklist`: expressions kept out of coprocessors.
    "CREATE TABLE expr_pushdown_blacklist (\n\
        name CHAR(100) NOT NULL,\n\
        store_type CHAR(100) NOT NULL DEFAULT 'tikv,tiflash,tidb',\n\
        reason VARCHAR(200)\n\
    )",
    // TiDB `mysql.opt_rule_blacklist`: disabled optimizer rules.
    "CREATE TABLE opt_rule_blacklist (\n\
        name CHAR(100) NOT NULL\n\
    )",
    // TiDB `mysql.analyze_jobs`: one row per finished manual/auto ANALYZE task.
    // Tests clear it with `DELETE` and read `job_info` back.
    "CREATE TABLE analyze_jobs (\n\
        id BIGINT NOT NULL AUTO_INCREMENT,\n\
        create_time TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,\n\
        update_time TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,\n\
        table_schema VARCHAR(64) NOT NULL DEFAULT '',\n\
        table_name VARCHAR(64) NOT NULL DEFAULT '',\n\
        partition_name VARCHAR(64) NOT NULL DEFAULT '',\n\
        job_info VARCHAR(256) NOT NULL DEFAULT '',\n\
        processed_rows BIGINT NOT NULL DEFAULT 0,\n\
        start_time TIMESTAMP NULL DEFAULT NULL,\n\
        end_time TIMESTAMP NULL DEFAULT NULL,\n\
        state VARCHAR(64) NOT NULL DEFAULT '',\n\
        fail_reason TEXT,\n\
        instance VARCHAR(512) NOT NULL DEFAULT '',\n\
        process_id BIGINT UNSIGNED NOT NULL DEFAULT 0,\n\
        remarks VARCHAR(256) NOT NULL DEFAULT '',\n\
        PRIMARY KEY (id)\n\
    )",
    // TiDB `mysql.tidb_background_subtask`: DDL/lightning background tasks.
    // Distributing reorg jobs insert `(id, state, checkpoint, summary)` rows
    // and patch `summary` in place, so every other column needs to be nullable.
    "CREATE TABLE tidb_background_subtask (\n\
        id BIGINT NOT NULL AUTO_INCREMENT,\n\
        step SMALLINT,\n\
        namespace VARCHAR(256),\n\
        task_key VARCHAR(256),\n\
        ddl_physical_tid BIGINT,\n\
        `type` INT,\n\
        exec_id VARCHAR(256),\n\
        exec_expired TIMESTAMP,\n\
        state SMALLINT,\n\
        checkpoint LONGBLOB,\n\
        concurrency SMALLINT,\n\
        create_time TIMESTAMP,\n\
        start_time TIMESTAMP,\n\
        state_update_time TIMESTAMP,\n\
        end_time TIMESTAMP,\n\
        meta LONGBLOB,\n\
        ordinal SMALLINT,\n\
        `error` LONGBLOB,\n\
        summary LONGBLOB,\n\
        PRIMARY KEY (id),\n\
        KEY task_key (namespace, task_key)\n\
    )",
    // TiDB `mysql.tidb_background_subtask_history`: finished-task archive with
    // the same columns (tests copy rows with `INSERT … SELECT *`).
    "CREATE TABLE tidb_background_subtask_history (\n\
        id BIGINT NOT NULL AUTO_INCREMENT,\n\
        step SMALLINT,\n\
        namespace VARCHAR(256),\n\
        task_key VARCHAR(256),\n\
        ddl_physical_tid BIGINT,\n\
        `type` INT,\n\
        exec_id VARCHAR(256),\n\
        exec_expired TIMESTAMP,\n\
        state SMALLINT,\n\
        checkpoint LONGBLOB,\n\
        concurrency SMALLINT,\n\
        create_time TIMESTAMP,\n\
        start_time TIMESTAMP,\n\
        state_update_time TIMESTAMP,\n\
        end_time TIMESTAMP,\n\
        meta LONGBLOB,\n\
        ordinal SMALLINT,\n\
        `error` LONGBLOB,\n\
        summary LONGBLOB,\n\
        PRIMARY KEY (id),\n\
        KEY task_key (namespace, task_key)\n\
    )",
];

/// Create the `mysql` schema and its system tables when the cluster has no
/// `mysql` database yet (TiDB `bootstrap()`). Existing storage keeps its
/// schemas untouched, so this is a one-shot bootstrap.
///
/// TiDB also ships an empty `test` schema (`CREATE DATABASE IF NOT EXISTS
/// test`), which suites `use` before creating their tables.
///
/// Returns whether anything was created, so the caller can persist the meta.
pub fn bootstrap_system_tables(meta: &mut Mutator) -> Result<bool> {
    let mut created = false;
    let dbs = meta.list_databases()?;
    let has = |name: &str| dbs.iter().any(|db| db.name.l().eq_ignore_ascii_case(name));
    if !has(TEST_SCHEMA) {
        let db_id = meta.gen_global_id()?;
        let db = DBInfo::new(db_id, TEST_SCHEMA);
        meta.create_database(&db)?;
        created = true;
    }
    let db_id = match dbs
        .iter()
        .find(|db| db.name.l().eq_ignore_ascii_case(MYSQL_SCHEMA))
    {
        Some(db) => db.id,
        None => {
            let db_id = meta.gen_global_id()?;
            let db = DBInfo::new(db_id, MYSQL_SCHEMA);
            meta.create_database(&db)?;
            created = true;
            db_id
        }
    };
    // Storage created by an older build already has the `mysql` schema, so
    // upgrade it table by table instead of skipping bootstrap wholesale.
    let existing: Vec<String> = meta
        .list_tables(db_id)?
        .into_iter()
        .map(|table| table.name.l().to_ascii_lowercase())
        .collect();
    let parser = Parser::new();
    for sql in SYSTEM_TABLES {
        let stmt = parser.parse_one_stmt(sql)?;
        let Statement::CreateTable(create) = stmt else {
            return Err(Error::unsupported("system table DDL is not CREATE TABLE"));
        };
        let table_id = meta.gen_global_id()?;
        let info = build_table_info(&create, table_id)?;
        if existing
            .iter()
            .any(|name| name.eq_ignore_ascii_case(info.name.l()))
        {
            continue;
        }
        meta.create_table_or_view(db_id, &info)?;
        created = true;
    }
    if created {
        meta.gen_schema_version()?;
    }
    Ok(created)
}
