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
use sealdb_meta::{DBInfo, Mutator, TableInfo, ViewInfo};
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
        summary JSON,\n\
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
        summary JSON,\n\
        PRIMARY KEY (id),\n\
        KEY task_key (namespace, task_key)\n\
    )",
    // TiDB `mysql.stats_meta`: per-table statistics metadata. SealDB serves
    // reads through the virtual table, but bootstrap keeps the TiDB shape so
    // KEY_COLUMN_USAGE / TABLE_CONSTRAINTS expose its clustered PRIMARY KEY.
    "CREATE TABLE stats_meta (\n\
        version BIGINT UNSIGNED NOT NULL,\n\
        table_id BIGINT NOT NULL,\n\
        modify_count BIGINT NOT NULL DEFAULT 0,\n\
        count BIGINT UNSIGNED NOT NULL DEFAULT 0,\n\
        snapshot BIGINT UNSIGNED NOT NULL DEFAULT 0,\n\
        last_stats_histograms_version BIGINT UNSIGNED DEFAULT NULL,\n\
        PRIMARY KEY (table_id) CLUSTERED,\n\
        INDEX idx_ver(version)\n\
    )",
    // TiDB `mysql.gc_delete_range`: pending DeleteRange jobs.
    "CREATE TABLE gc_delete_range (\n\
        job_id BIGINT NOT NULL COMMENT 'the DDL job ID',\n\
        element_id BIGINT NOT NULL COMMENT 'the schema element ID',\n\
        start_key VARCHAR(255) NOT NULL COMMENT 'encoded in hex',\n\
        end_key VARCHAR(255) NOT NULL COMMENT 'encoded in hex',\n\
        ts BIGINT NOT NULL COMMENT 'timestamp in uint64',\n\
        UNIQUE KEY delete_range_index (job_id, element_id)\n\
    )",
    // TiDB `mysql.gc_delete_range_done`: finished DeleteRange jobs.
    "CREATE TABLE gc_delete_range_done (\n\
        job_id BIGINT NOT NULL COMMENT 'the DDL job ID',\n\
        element_id BIGINT NOT NULL COMMENT 'the schema element ID',\n\
        start_key VARCHAR(255) NOT NULL COMMENT 'encoded in hex',\n\
        end_key VARCHAR(255) NOT NULL COMMENT 'encoded in hex',\n\
        ts BIGINT NOT NULL COMMENT 'timestamp in uint64',\n\
        UNIQUE KEY delete_range_done_index (job_id, element_id)\n\
    )",
];

/// TiDB bootstrap system views: `(schema, name, columns DDL, select text)`.
const SYSTEM_VIEWS: &[(&str, &str, &str, &str)] = &[
    (
        "mysql",
        "tidb_mdl_view",
        "CREATE TABLE tidb_mdl_view (\n\
            job_id BIGINT, db_name VARCHAR(64), table_name VARCHAR(64),\n\
            query TEXT, session_id BIGINT UNSIGNED, start_time DATETIME,\n\
            SQL_DIGESTS VARCHAR(4096)\n\
        )",
        "SELECT tidb_mdl_info.job_id, JSON_UNQUOTE(JSON_EXTRACT(CAST(CAST(job_meta AS CHAR) AS JSON), '$.schema_name')) AS db_name, JSON_UNQUOTE(JSON_EXTRACT(CAST(CAST(job_meta AS CHAR) AS JSON), '$.table_name')) AS table_name, JSON_UNQUOTE(JSON_EXTRACT(CAST(CAST(job_meta AS CHAR) AS JSON), '$.query')) AS query, session_id, cluster_tidb_trx.start_time, tidb_decode_sql_digests(all_sql_digests, 4096) AS SQL_DIGESTS FROM mysql.tidb_ddl_job, mysql.tidb_mdl_info, information_schema.cluster_tidb_trx WHERE tidb_ddl_job.job_id=tidb_mdl_info.job_id AND CONCAT(',', tidb_mdl_info.table_ids, ',') REGEXP CONCAT(',(', REPLACE(cluster_tidb_trx.related_table_ids, ',', '|'), '),') != 0",
    ),
    (
        "sys",
        "schema_unused_indexes",
        "CREATE TABLE schema_unused_indexes (\n\
            object_schema VARCHAR(64), object_name VARCHAR(64),\n\
            index_name VARCHAR(64)\n\
        )",
        "SELECT table_schema AS object_schema, table_name AS object_name, index_name FROM information_schema.cluster_tidb_index_usage WHERE table_schema NOT IN ('sys', 'mysql', 'INFORMATION_SCHEMA', 'PERFORMANCE_SCHEMA') AND index_name != 'PRIMARY' GROUP BY table_schema, table_name, index_name HAVING sum(last_access_time) IS NULL",
    ),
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
    let existing: Vec<TableInfo> = meta.list_tables(db_id)?;
    let parser = Parser::new();
    for sql in SYSTEM_TABLES {
        let stmt = parser.parse_one_stmt(sql)?;
        let Statement::CreateTable(create) = stmt else {
            return Err(Error::unsupported("system table DDL is not CREATE TABLE"));
        };
        let table_id = meta.gen_global_id()?;
        let info = build_table_info(&create, table_id)?;
        if let Some(mut current) = existing
            .iter()
            .find(|table| table.name.l().eq_ignore_ascii_case(info.name.l()))
            .cloned()
        {
            if upgrade_system_table_columns(&mut current, &info) {
                meta.update_table(db_id, &current)?;
                created = true;
            }
            continue;
        }
        meta.create_table_or_view(db_id, &info)?;
        created = true;
    }
    let sys_db_id = {
        let dbs = meta.list_databases()?;
        match dbs
            .iter()
            .find(|db| db.name.l().eq_ignore_ascii_case("sys"))
        {
            Some(db) => db.id,
            None => {
                let sys_db_id = meta.gen_global_id()?;
                let db = DBInfo::new(sys_db_id, "sys");
                meta.create_database(&db)?;
                created = true;
                sys_db_id
            }
        }
    };
    let sys_existing: Vec<TableInfo> = meta.list_tables(sys_db_id)?;
    for (schema, name, ddl, select_stmt) in SYSTEM_VIEWS {
        let target_db = if *schema == "mysql" { db_id } else { sys_db_id };
        let existing_tables = if *schema == "mysql" {
            &existing
        } else {
            &sys_existing
        };
        if existing_tables
            .iter()
            .any(|table| table.name.l().eq_ignore_ascii_case(name))
        {
            continue;
        }
        let Statement::CreateTable(create) = parser.parse_one_stmt(ddl)? else {
            return Err(Error::unsupported("system view DDL is not CREATE TABLE"));
        };
        let table_id = meta.gen_global_id()?;
        let mut info = build_table_info(&create, table_id)?;
        info.view = Some(ViewInfo {
            algorithm: "UNDEFINED".to_string(),
            definer: String::new(),
            security: "INVOKER".to_string(),
            select_stmt: (*select_stmt).to_string(),
            check_option: "NONE".to_string(),
            cols: Vec::new(),
        });
        meta.create_table_or_view(target_db, &info)?;
        created = true;
    }
    if created {
        meta.gen_schema_version()?;
    }
    Ok(created)
}

/// Align an existing `mysql` system table with the current bootstrap DDL.
///
/// Storage created by an older build keeps the definition it was born with
/// (`CREATE TABLE` bootstrap only adds missing tables). When a system table's
/// column definition changes — e.g. `tidb_background_subtask.summary` moving
/// from `LONGBLOB` to `JSON` — refresh the stored column metadata in place,
/// preserving column ids and offsets so existing rows still decode, and append
/// any column introduced after the table was created.
fn upgrade_system_table_columns(current: &mut TableInfo, expected: &TableInfo) -> bool {
    let mut changed = false;
    let mut next_id = current.max_col_id.max(
        current
            .columns
            .iter()
            .map(|column| column.id)
            .max()
            .unwrap_or(0),
    );
    let mut next_offset = current
        .columns
        .iter()
        .map(|column| column.offset)
        .max()
        .map_or(0, |offset| offset + 1);
    for wanted in &expected.columns {
        if let Some(column) = current
            .columns
            .iter_mut()
            .find(|column| column.name.l().eq_ignore_ascii_case(wanted.name.l()))
        {
            if column.field_type != wanted.field_type {
                column.field_type = wanted.field_type.clone();
                changed = true;
            }
            if column.default_expr != wanted.default_expr
                || column.default_is_expr != wanted.default_is_expr
                || column.no_default != wanted.no_default
                || column.origin_default_expr != wanted.origin_default_expr
                || column.auto_increment != wanted.auto_increment
                || column.generated_expr != wanted.generated_expr
                || column.generated_stored != wanted.generated_stored
                || column.hidden != wanted.hidden
                || column.comment != wanted.comment
                || column.on_update_expr != wanted.on_update_expr
            {
                column.default_expr = wanted.default_expr.clone();
                column.default_is_expr = wanted.default_is_expr;
                column.no_default = wanted.no_default;
                column.origin_default_expr = wanted.origin_default_expr.clone();
                column.auto_increment = wanted.auto_increment;
                column.generated_expr = wanted.generated_expr.clone();
                column.generated_stored = wanted.generated_stored;
                column.hidden = wanted.hidden;
                column.comment = wanted.comment.clone();
                column.on_update_expr = wanted.on_update_expr.clone();
                changed = true;
            }
        } else {
            let mut added = wanted.clone();
            next_id += 1;
            added.id = next_id;
            added.offset = next_offset;
            next_offset += 1;
            current.columns.push(added);
            changed = true;
        }
    }
    if changed {
        current.max_col_id = next_id;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use sealdb_types::field_type::{TYPE_JSON, TYPE_LONG_BLOB};

    #[test]
    fn upgrade_existing_system_table_columns_refreshes_summary_type() {
        let parser = Parser::new();
        let sql = SYSTEM_TABLES
            .iter()
            .find(|sql| sql.contains("CREATE TABLE tidb_background_subtask ("))
            .expect("background subtask DDL");
        let Statement::CreateTable(create) = parser.parse_one_stmt(sql).expect("parse") else {
            panic!("system table DDL is not CREATE TABLE");
        };
        let expected = build_table_info(&create, 100).expect("table info");
        let mut current = expected.clone();
        let summary = current
            .columns
            .iter_mut()
            .find(|column| column.name.l().eq_ignore_ascii_case("summary"))
            .expect("summary column");
        summary.field_type.tp = TYPE_LONG_BLOB;
        summary.field_type.charset = "binary".to_string();
        assert!(upgrade_system_table_columns(&mut current, &expected));
        let summary = current
            .columns
            .iter()
            .find(|column| column.name.l().eq_ignore_ascii_case("summary"))
            .expect("summary column");
        assert_eq!(summary.field_type.tp, TYPE_JSON);
        assert_eq!(
            summary.field_type,
            expected
                .columns
                .iter()
                .find(|column| column.name.l().eq_ignore_ascii_case("summary"))
                .expect("summary column")
                .field_type
        );
        assert!(!upgrade_system_table_columns(&mut current, &expected));
    }
}
