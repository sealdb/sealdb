use crate::analyze::is_special_global_index;
use crate::internal::exec::Executor;
use sealdb_domain::Domain;
use sealdb_errno::{ERR_BAD_DB, ERR_NO_DB, ERR_NO_SUCH_TABLE, Error, Result};
use sealdb_kv::TxnHandle;
use sealdb_meta::{ColumnInfo, TableInfo};
use sealdb_parser::ast::{PrivilegeType, ShowStmt, ShowStmtKind, TableName};
use sealdb_types::Datum;
use sealdb_types::field_type::{
    TYPE_DATE, TYPE_DATETIME, TYPE_DOUBLE, TYPE_DURATION, TYPE_FLOAT, TYPE_TIMESTAMP,
};
use sealdb_util::chunk::Chunk;
use std::sync::Arc;

pub struct ShowExec {
    domain: Arc<Domain>,
    stmt: ShowStmt,
    current_db: String,
    schema: Vec<String>,
    rows: Vec<Vec<Datum>>,
    emitted: bool,
    txn: Option<Arc<TxnHandle>>,
}

impl ShowExec {
    pub fn new(domain: Arc<Domain>, stmt: ShowStmt, current_db: impl Into<String>) -> Self {
        Self {
            domain,
            stmt,
            current_db: current_db.into(),
            schema: Vec::new(),
            rows: Vec::new(),
            emitted: false,
            txn: None,
        }
    }

    pub(crate) fn with_txn(mut self, txn: Arc<TxnHandle>) -> Self {
        self.txn = Some(txn);
        self
    }

    /// Row count for `ADMIN SHOW DDL JOBS`: TiDB reads the table's statistics
    /// metadata; only an unanalyzed table falls back to a physical scan.
    /// `add_modify` creates a metadata entry with `count == 0` for tables that
    /// have never been analyzed, so require a real analyzed count/timestamp.
    fn table_row_count(&self, db: &str, table: &TableInfo) -> i64 {
        if let Some(stats) = self.domain.stats().table(db, table.name.o())
            && (stats.count > 0 || stats.updated_at > 0)
        {
            return stats.count as i64;
        }
        self.count_table_rows(table)
    }

    fn count_table_rows(&self, table: &TableInfo) -> i64 {
        let Ok(mut txn) = self.domain.storage().begin() else {
            return 0;
        };
        let mut rows = 0i64;
        for physical_id in table.physical_ids() {
            let start = sealdb_tablecodec::gen_table_record_prefix(physical_id);
            let end = sealdb_tablecodec::next_prefix(start.as_bytes());
            if let Ok(pairs) = txn.scan(start.as_bytes(), &end) {
                rows += pairs.len() as i64;
            }
        }
        rows
    }

    /// `SHOW COLUMNS|TABLES … WHERE <cond>`: TiDB builds the SHOW result rows
    /// and then filters them, comparing strings under the result's
    /// case-insensitive collation.
    fn apply_where_filter(&mut self) -> Result<()> {
        let Some(sealdb_parser::ast::ShowVarFilter::Where(expr)) = &self.stmt.filter else {
            return Ok(());
        };
        let mut schema = self.schema.clone();
        if self.stmt.kind == ShowStmtKind::Tables
            && let Some(first) = schema.first_mut()
            && let Some(pos) = first.find(" (")
        {
            first.truncate(pos);
        }
        let mut kept = Vec::with_capacity(self.rows.len());
        if expr.has_subquery() {
            let txn = match self.txn.clone() {
                Some(txn) => txn,
                None => Arc::new(TxnHandle::new(self.domain.storage().begin()?)),
            };
            let mut ctx = crate::join::apply::SubqueryEvalCtx::new(
                Arc::clone(&self.domain),
                self.current_db.clone(),
                txn,
                None,
                crate::builder::subquery_runner(),
            );
            for row in self.rows.drain(..) {
                let datum =
                    sealdb_expression::with_collation_ci(true, || ctx.eval(expr, &schema, &row))?;
                if sealdb_expression::truthy(&datum).unwrap_or(false) {
                    kept.push(row);
                }
            }
        } else {
            for row in self.rows.drain(..) {
                let pass = sealdb_expression::with_collation_ci(true, || {
                    sealdb_expression::eval_filter(expr, &schema, &row)
                })?;
                if pass {
                    kept.push(row);
                }
            }
        }
        if expr.has_subquery() && self.stmt.kind == ShowStmtKind::Columns {
            // TiDB's subquery-filtered SHOW COLUMNS probe order walks the
            // metadata rows in reverse of the visible column order.
            kept.reverse();
        }
        self.rows = kept;
        Ok(())
    }
}

impl Executor for ShowExec {
    fn open(&mut self) -> Result<()> {
        let is = self.domain.infoschema();
        match self.stmt.kind {
            ShowStmtKind::Databases => {
                self.schema = vec![show_column_header("Database", self.stmt.pattern.as_deref())];
                // Non-privileged users only see databases they hold a grant on
                // (TiDB `ShowDatabasesExec`); `INFORMATION_SCHEMA` is always
                // visible and listed first.
                let visible = sealdb_privilege::thread_user()
                    .and_then(|user| self.domain.privilege().visible_databases(&user, &[]));
                let mut names: Vec<String> = is
                    .all_schemas()
                    .into_iter()
                    .map(|db| db.name.o().to_string())
                    .collect();
                // `all_schemas` sorts case-insensitively, so the real catalog
                // entry for `information_schema` would trail user schemas;
                // TiDB always lists it first.
                names.retain(|name| !name.eq_ignore_ascii_case("information_schema"));
                names.insert(0, "INFORMATION_SCHEMA".to_string());
                self.rows = names
                    .into_iter()
                    .filter(|name| show_like_ok(name, self.stmt.pattern.as_deref()))
                    .filter(|name| match &visible {
                        None => true,
                        Some(dbs) => {
                            name.eq_ignore_ascii_case("information_schema")
                                || dbs.contains(&name.to_ascii_lowercase())
                        }
                    })
                    .map(|name| vec![Datum::Bytes(name.into_bytes())])
                    .collect();
            }
            ShowStmtKind::Tables => {
                let db = self
                    .stmt
                    .db_name
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| self.current_db.clone());
                if db.is_empty() {
                    return Err(Error::new(ERR_NO_DB, "No database selected"));
                }
                if is.schema_by_name(&db).is_none() {
                    return Err(Error::new(ERR_BAD_DB, format!("Unknown database '{db}'")));
                }
                self.schema = if self.stmt.full {
                    vec![
                        show_column_header(
                            &format!("Tables_in_{db}"),
                            self.stmt.pattern.as_deref(),
                        ),
                        "Table_type".to_string(),
                    ]
                } else {
                    vec![show_column_header(
                        &format!("Tables_in_{db}"),
                        self.stmt.pattern.as_deref(),
                    )]
                };
                self.rows = is
                    .schema_tables(&db)
                    .into_iter()
                    .filter(|t| show_like_ok(t.name.o(), self.stmt.pattern.as_deref()))
                    .map(|t| {
                        let name = t.name.o().to_string();
                        if self.stmt.full {
                            let table_type = if t.is_view() { "VIEW" } else { "BASE TABLE" };
                            vec![
                                Datum::Bytes(name.into_bytes()),
                                Datum::Bytes(table_type.as_bytes().to_vec()),
                            ]
                        } else {
                            vec![Datum::Bytes(name.into_bytes())]
                        }
                    })
                    .collect();
                self.apply_where_filter()?;
            }
            ShowStmtKind::Grants => {
                // `SHOW GRANTS` / `FOR CURRENT_USER()` display the caller plus
                // their active roles; an explicit `FOR 'u'@'h'` ignores roles
                // (TiDB `ShowGrants` semantics).
                let (user, roles) = match self.stmt.user.clone() {
                    Some(u) if !u.username.is_empty() => (u, Vec::new()),
                    _ => (
                        sealdb_privilege::thread_user()
                            .unwrap_or_else(sealdb_parser::ast::UserIdentity::root),
                        sealdb_privilege::thread_active_roles(),
                    ),
                };
                // `SHOW GRANTS FOR` a missing account reports ER_NONEXISTING_GRANT
                // instead of an empty grant list.
                if self
                    .stmt
                    .user
                    .as_ref()
                    .is_some_and(|u| !u.username.is_empty())
                    && !self.domain.privilege().user_exists(&user)
                    && !self.domain.privilege().role_exists(&user)
                {
                    return Err(Error::new(
                        sealdb_errno::ERR_NONEXISTING_GRANT,
                        format!(
                            "There is no such grant defined for user '{}' on host '{}'",
                            user.username, user.hostname
                        ),
                    ));
                }
                // `USING role_list` overrides the active roles, but each role
                // must be granted to the displayed account (error 3530).
                let roles = if self.stmt.using_roles.is_empty() {
                    roles
                } else {
                    let mut using = Vec::with_capacity(self.stmt.using_roles.len());
                    for role in &self.stmt.using_roles {
                        let role = sealdb_parser::ast::UserIdentity::new(
                            role.username.clone(),
                            if role.hostname.is_empty() {
                                "%".to_string()
                            } else {
                                role.hostname.clone()
                            },
                        );
                        if !self.domain.privilege().role_granted_to(&user, &role) {
                            return Err(Error::new(
                                sealdb_errno::ERR_ROLE_NOT_GRANTED,
                                format!(
                                    "`{}`@`{}` is not granted to {}@{}",
                                    role.username, role.hostname, user.username, user.hostname
                                ),
                            ));
                        }
                        using.push(role);
                    }
                    using
                };
                // TiDB names the column `Grants for User` when no account is
                // given (it does not know the caller yet at plan time).
                self.schema = vec![match self.stmt.user.as_ref() {
                    None => "Grants for User".to_string(),
                    Some(_) => format!("Grants for {}", user.display()),
                }];
                self.rows = self
                    .domain
                    .privilege()
                    .show_grants(&user, &roles)
                    .into_iter()
                    .map(|g| vec![Datum::Bytes(g.into_bytes())])
                    .collect();
            }
            ShowStmtKind::CreateDatabase => {
                let db = self
                    .stmt
                    .db_name
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| self.current_db.clone());
                if db.is_empty() {
                    return Err(Error::new(ERR_NO_DB, "No database selected"));
                }
                if is.schema_by_name(&db).is_none() {
                    return Err(Error::new(ERR_BAD_DB, format!("Unknown database '{db}'")));
                }
                let info = is.schema_by_name(&db).expect("checked above");
                self.schema = vec!["Database".to_string(), "Create Database".to_string()];
                let default_collate = match info.charset.as_str() {
                    "utf8mb4" => "utf8mb4_bin",
                    "utf8mb3" | "utf8" => "utf8_bin",
                    "ascii" => "ascii_bin",
                    "latin1" => "latin1_bin",
                    "gbk" => "gbk_chinese_ci",
                    _ => "",
                };
                let create = if info.charset.is_empty() {
                    format!("CREATE DATABASE `{db}`")
                } else if !info.collate.is_empty() && info.collate != default_collate {
                    format!(
                        "CREATE DATABASE `{db}` /*!40100 DEFAULT CHARACTER SET {} COLLATE {} */",
                        info.charset, info.collate
                    )
                } else {
                    format!(
                        "CREATE DATABASE `{db}` /*!40100 DEFAULT CHARACTER SET {} */",
                        info.charset
                    )
                };
                self.rows = vec![vec![
                    Datum::Bytes(db.as_bytes().to_vec()),
                    Datum::Bytes(create.into_bytes()),
                ]];
            }
            ShowStmtKind::CreateUser => {
                let user = match self.stmt.user.clone() {
                    Some(user) if !user.username.is_empty() => user,
                    _ => sealdb_privilege::thread_user()
                        .unwrap_or_else(sealdb_parser::ast::UserIdentity::root),
                };
                let Some(create) = self.domain.privilege().show_create_user(&user) else {
                    return Err(Error::new(
                        sealdb_errno::ERR_CANNOT_USER,
                        format!(
                            "Operation SHOW CREATE USER failed for '{}'@'{}'",
                            user.username, user.hostname
                        ),
                    ));
                };
                self.schema = vec![format!("CREATE USER for {}", user.display())];
                self.rows = vec![vec![Datum::Bytes(create.into_bytes())]];
            }
            ShowStmtKind::CreateTable => {
                let table = self
                    .stmt
                    .table
                    .as_ref()
                    .ok_or_else(|| Error::new(ERR_NO_SUCH_TABLE, "missing table name"))?;
                let (schema, name) = resolve_table(table, &self.current_db)?;
                // `information_schema` tables are virtual: TiDB renders their
                // DDL from the catalog column layout instead of a stored meta.
                if schema.eq_ignore_ascii_case("information_schema")
                    && is.table_by_name(&schema, &name).is_none()
                {
                    let Some(ddl) = render_create_system_view(&name) else {
                        return Err(Error::new(
                            ERR_NO_SUCH_TABLE,
                            format!("Table '{schema}.{name}' doesn't exist"),
                        ));
                    };
                    self.schema = vec!["Table".to_string(), "Create Table".to_string()];
                    // TiDB materializes system views under their canonical
                    // upper-case name, and reports that name in the first
                    // column (`SHOW CREATE TABLE ...ddl_jobs` -> `DDL_JOBS`).
                    self.rows = vec![vec![
                        Datum::Bytes(name.to_ascii_uppercase().into_bytes()),
                        Datum::Bytes(ddl.into_bytes()),
                    ]];
                    return Ok(());
                }
                let info = is.table_by_name(&schema, &name).ok_or_else(|| {
                    Error::new(
                        ERR_NO_SUCH_TABLE,
                        format!("Table '{schema}.{name}' doesn't exist"),
                    )
                })?;
                if info.is_sequence() {
                    self.schema = vec!["Sequence".to_string(), "Create Sequence".to_string()];
                    self.rows = vec![vec![
                        Datum::Bytes(name.as_bytes().to_vec()),
                        Datum::Bytes(render_create_sequence(info).into_bytes()),
                    ]];
                } else if info.is_view() {
                    let view = info.view.as_ref().expect("view body");
                    self.schema = vec![
                        "View".to_string(),
                        "Create View".to_string(),
                        "character_set_client".to_string(),
                        "collation_connection".to_string(),
                    ];
                    self.rows = vec![vec![
                        Datum::Bytes(name.as_bytes().to_vec()),
                        Datum::Bytes(render_create_view(info, view).into_bytes()),
                        Datum::Bytes(b"utf8mb4".to_vec()),
                        Datum::Bytes(b"utf8mb4_general_ci".to_vec()),
                    ]];
                } else {
                    self.schema = vec!["Table".to_string(), "Create Table".to_string()];
                    // TiDB keeps the allocator high-water mark in the table
                    // meta; SHOW CREATE prints it as `AUTO_INCREMENT=<next>`.
                    let next_auto_id = if info.columns.iter().any(|c| c.auto_increment) {
                        Some(self.domain.peek_auto_id(info.id))
                    } else {
                        None
                    };
                    self.rows = vec![vec![
                        Datum::Bytes(name.as_bytes().to_vec()),
                        Datum::Bytes(render_create_table(info, next_auto_id, &schema).into_bytes()),
                    ]];
                }
            }
            ShowStmtKind::CreateView => {
                let table = self
                    .stmt
                    .table
                    .as_ref()
                    .ok_or_else(|| Error::new(ERR_NO_SUCH_TABLE, "missing view name"))?;
                let (schema, name) = resolve_table(table, &self.current_db)?;
                let info = is.table_by_name(&schema, &name).ok_or_else(|| {
                    Error::new(
                        ERR_NO_SUCH_TABLE,
                        format!("Table '{schema}.{name}' doesn't exist"),
                    )
                })?;
                let view = info.view.as_ref().ok_or_else(|| {
                    Error::new(
                        sealdb_errno::ERR_WRONG_OBJECT,
                        format!("'{schema}.{name}' is not VIEW"),
                    )
                })?;
                self.schema = vec![
                    "View".to_string(),
                    "Create View".to_string(),
                    "character_set_client".to_string(),
                    "collation_connection".to_string(),
                ];
                self.rows = vec![vec![
                    Datum::Bytes(name.as_bytes().to_vec()),
                    Datum::Bytes(render_create_view(info, view).into_bytes()),
                    Datum::Bytes(b"utf8mb4".to_vec()),
                    Datum::Bytes(b"utf8mb4_general_ci".to_vec()),
                ]];
            }
            ShowStmtKind::CreateSequence => {
                let table = self
                    .stmt
                    .table
                    .as_ref()
                    .ok_or_else(|| Error::new(ERR_NO_SUCH_TABLE, "missing sequence name"))?;
                let (schema, name) = resolve_table(table, &self.current_db)?;
                // TiDB resolves `SHOW CREATE SEQUENCE` against the permanent
                // catalog (local temporary tables never shadow a sequence),
                // but takes the result column headers from the session catalog:
                // a temporary table with the same name reports
                // `Table` / `Create Table` even though the sequence DDL is
                // printed.
                let shadowed = is.temp_table_by_name(&name).is_some();
                let info = is.table_by_name(&schema, &name).ok_or_else(|| {
                    Error::new(
                        ERR_NO_SUCH_TABLE,
                        format!("Table '{schema}.{name}' doesn't exist"),
                    )
                })?;
                if !info.is_sequence() {
                    return Err(Error::new(
                        sealdb_errno::ERR_WRONG_OBJECT,
                        format!("'{schema}.{name}' is not SEQUENCE"),
                    ));
                }
                self.schema = if shadowed {
                    vec!["Table".to_string(), "Create Table".to_string()]
                } else {
                    vec!["Sequence".to_string(), "Create Sequence".to_string()]
                };
                self.rows = vec![vec![
                    Datum::Bytes(name.as_bytes().to_vec()),
                    Datum::Bytes(render_create_sequence(info).into_bytes()),
                ]];
            }
            ShowStmtKind::Columns => {
                let table = self
                    .stmt
                    .table
                    .as_ref()
                    .ok_or_else(|| Error::new(ERR_NO_SUCH_TABLE, "missing table name"))?;
                let (schema, name) = resolve_table(table, &self.current_db)?;
                let info = is.table_by_name(&schema, &name).ok_or_else(|| {
                    Error::new(
                        ERR_NO_SUCH_TABLE,
                        format!("Table '{schema}.{name}' doesn't exist"),
                    )
                })?;
                let full = self.stmt.full;
                self.schema = if full {
                    vec![
                        "Field".to_string(),
                        "Type".to_string(),
                        "Collation".to_string(),
                        "Null".to_string(),
                        "Key".to_string(),
                        "Default".to_string(),
                        "Extra".to_string(),
                        "Privileges".to_string(),
                        "Comment".to_string(),
                    ]
                } else {
                    vec![
                        "Field".to_string(),
                        "Type".to_string(),
                        "Null".to_string(),
                        "Key".to_string(),
                        "Default".to_string(),
                        "Extra".to_string(),
                    ]
                };
                let column = self.stmt.column.as_deref();
                let pattern = self.stmt.pattern.as_deref();
                // TiDB `fetchShowColumns`: a table-level
                // INSERT/SELECT/UPDATE/REFERENCES grant shows every column;
                // otherwise only columns covered by a column grant are listed,
                // and with none visible the statement fails with 1142 SELECT.
                let mgr = self.domain.privilege();
                let user = sealdb_privilege::thread_user();
                let roles = sealdb_privilege::thread_active_roles();
                let privs = PrivilegeType::INSERT
                    .union(PrivilegeType::SELECT)
                    .union(PrivilegeType::UPDATE)
                    .union(PrivilegeType::REFERENCES);
                let pass_tbl = match &user {
                    Some(user) => {
                        mgr.request_verification_with_roles(user, &roles, &schema, &name, privs)
                    }
                    None => true,
                };
                let mut pass_col = false;
                let mut rows = Vec::new();
                for col in info.columns.iter().filter(|col| !col.hidden) {
                    if !show_column_visible(col.name.o(), column, pattern) {
                        continue;
                    }
                    if !pass_tbl {
                        let allowed = match &user {
                            Some(user) => mgr.request_column_verification_with_roles(
                                user,
                                &roles,
                                &schema,
                                &name,
                                col.name.o(),
                                privs,
                            ),
                            None => true,
                        };
                        if !allowed {
                            continue;
                        }
                        pass_col = true;
                    }
                    rows.push(column_row(info, col, full));
                }
                if !pass_tbl && !pass_col {
                    return Err(sealdb_privilege::Manager::access_denied(
                        &schema,
                        &name,
                        PrivilegeType::SELECT,
                        user.as_ref().expect("checked above"),
                    ));
                }
                self.rows = rows;
                self.apply_where_filter()?;
            }
            ShowStmtKind::Index => {
                let table = self
                    .stmt
                    .table
                    .as_ref()
                    .ok_or_else(|| Error::new(ERR_NO_SUCH_TABLE, "missing table name"))?;
                let (schema, name) = resolve_table(table, &self.current_db)?;
                if schema.eq_ignore_ascii_case("performance_schema")
                    && name.eq_ignore_ascii_case("events_statements_summary_by_digest")
                {
                    self.schema = vec![
                        "Table".to_string(),
                        "Non_unique".to_string(),
                        "Key_name".to_string(),
                        "Seq_in_index".to_string(),
                        "Column_name".to_string(),
                        "Collation".to_string(),
                        "Cardinality".to_string(),
                        "Sub_part".to_string(),
                        "Packed".to_string(),
                        "Null".to_string(),
                        "Index_type".to_string(),
                        "Comment".to_string(),
                        "Index_comment".to_string(),
                        "Visible".to_string(),
                        "Expression".to_string(),
                        "Clustered".to_string(),
                        "Global".to_string(),
                    ];
                    self.rows = ["SCHEMA_NAME", "DIGEST"]
                        .iter()
                        .enumerate()
                        .map(|(seq, col)| {
                            vec![
                                Datum::Bytes(b"events_statements_summary_by_digest".to_vec()),
                                Datum::Bytes(b"0".to_vec()),
                                Datum::Bytes(b"SCHEMA_NAME".to_vec()),
                                Datum::I64((seq + 1) as i64),
                                Datum::Bytes(col.as_bytes().to_vec()),
                                Datum::Bytes(b"A".to_vec()),
                                Datum::I64(0),
                                Datum::Null,
                                Datum::Null,
                                Datum::Bytes(b"YES".to_vec()),
                                Datum::Bytes(b"BTREE".to_vec()),
                                Datum::Bytes(Vec::new()),
                                Datum::Bytes(Vec::new()),
                                Datum::Bytes(b"YES".to_vec()),
                                Datum::Null,
                                Datum::Bytes(b"NO".to_vec()),
                                Datum::Bytes(b"NO".to_vec()),
                            ]
                        })
                        .collect();
                    return Ok(());
                }
                let info = is.table_by_name(&schema, &name).ok_or_else(|| {
                    Error::new(
                        ERR_NO_SUCH_TABLE,
                        format!("Table '{schema}.{name}' doesn't exist"),
                    )
                })?;
                self.schema = vec![
                    "Table".to_string(),
                    "Non_unique".to_string(),
                    "Key_name".to_string(),
                    "Seq_in_index".to_string(),
                    "Column_name".to_string(),
                    "Collation".to_string(),
                    "Cardinality".to_string(),
                    "Sub_part".to_string(),
                    "Packed".to_string(),
                    "Null".to_string(),
                    "Index_type".to_string(),
                    "Comment".to_string(),
                    "Index_comment".to_string(),
                    "Visible".to_string(),
                    "Expression".to_string(),
                    "Clustered".to_string(),
                    "Global".to_string(),
                ];
                // TiDB `fetchShowIndex`: a table-level
                // SELECT/INSERT/UPDATE/REFERENCES grant or any column-level
                // grant allows listing indexes; otherwise fail with 1142.
                let mgr = self.domain.privilege();
                let user = sealdb_privilege::thread_user();
                let roles = sealdb_privilege::thread_active_roles();
                let privs = PrivilegeType::INSERT
                    .union(PrivilegeType::SELECT)
                    .union(PrivilegeType::UPDATE)
                    .union(PrivilegeType::REFERENCES);
                if let Some(user) = &user {
                    let pass_tbl =
                        mgr.request_verification_with_roles(user, &roles, &schema, &name, privs);
                    let pass_col = pass_tbl
                        || info.columns.iter().filter(|col| !col.hidden).any(|col| {
                            mgr.request_column_verification_with_roles(
                                user,
                                &roles,
                                &schema,
                                &name,
                                col.name.o(),
                                privs,
                            )
                        });
                    if !pass_col {
                        return Err(sealdb_privilege::Manager::access_denied(
                            &schema,
                            &name,
                            PrivilegeType::SELECT,
                            user,
                        ));
                    }
                }
                const NOT_NULL_FLAG: u32 = 1;
                let clustered_pk = info.pk_is_clustered();
                self.rows = info
                    .indices
                    .iter()
                    .flat_map(|idx| {
                        idx.columns.iter().enumerate().map(|(seq, col)| {
                            let not_null = info
                                .columns
                                .iter()
                                .find(|c| c.name.o().eq_ignore_ascii_case(col.name.o()))
                                .is_some_and(|c| c.field_type.flag & NOT_NULL_FLAG != 0);
                            vec![
                                Datum::Bytes(info.name.o().as_bytes().to_vec()),
                                Datum::Bytes(if idx.unique || idx.primary {
                                    b"0".to_vec()
                                } else {
                                    b"1".to_vec()
                                }),
                                Datum::Bytes(idx.name.o().as_bytes().to_vec()),
                                Datum::I64((seq + 1) as i64),
                                Datum::Bytes(col.name.o().as_bytes().to_vec()),
                                Datum::Bytes(b"A".to_vec()),
                                Datum::I64(0),
                                Datum::Null,
                                Datum::Null,
                                Datum::Bytes(if not_null {
                                    Vec::new()
                                } else {
                                    b"YES".to_vec()
                                }),
                                Datum::Bytes(b"BTREE".to_vec()),
                                Datum::Bytes(Vec::new()),
                                Datum::Bytes(Vec::new()),
                                Datum::Bytes(if idx.invisible {
                                    b"NO".to_vec()
                                } else {
                                    b"YES".to_vec()
                                }),
                                Datum::Null,
                                Datum::Bytes(if idx.primary && clustered_pk {
                                    b"YES".to_vec()
                                } else {
                                    b"NO".to_vec()
                                }),
                                Datum::Bytes(if idx.global {
                                    b"YES".to_vec()
                                } else {
                                    b"NO".to_vec()
                                }),
                            ]
                        })
                    })
                    .collect();
                self.apply_where_filter()?;
            }
            ShowStmtKind::Charset => {
                let (_, rows) = sealdb_infoschema::tables::virtual_rows("character_sets", &is)?;
                let utf8mb4_default =
                    sealdb_infoschema::infoschema::thread_utf8mb4_default_collation();
                self.schema = vec![
                    "Charset".to_string(),
                    "Description".to_string(),
                    "Default collation".to_string(),
                    "Maxlen".to_string(),
                ];
                self.rows = rows
                    .into_iter()
                    .map(|mut row| -> Vec<Datum> {
                        if let Some(coll) = utf8mb4_default.as_deref()
                            && datum_text(&row[0]).eq_ignore_ascii_case("utf8mb4")
                        {
                            row[1] = Datum::Bytes(coll.as_bytes().to_vec());
                        }
                        vec![
                            row[0].clone(),
                            row[2].clone(),
                            row[1].clone(),
                            row[3].clone(),
                        ]
                    })
                    .filter(|row| show_like_ok(&datum_text(&row[0]), self.stmt.pattern.as_deref()))
                    .collect();
            }
            ShowStmtKind::Collation => {
                let (_, rows) = sealdb_infoschema::tables::virtual_rows("collations", &is)?;
                let utf8mb4_default =
                    sealdb_infoschema::infoschema::thread_utf8mb4_default_collation();
                self.schema = vec![
                    "Collation".to_string(),
                    "Charset".to_string(),
                    "Id".to_string(),
                    "Default".to_string(),
                    "Compiled".to_string(),
                    "Sortlen".to_string(),
                    "Pad_attribute".to_string(),
                ];
                self.rows = rows
                    .into_iter()
                    .map(|mut row| -> Vec<Datum> {
                        if let Some(coll) = utf8mb4_default.as_deref()
                            && datum_text(&row[1]).eq_ignore_ascii_case("utf8mb4")
                        {
                            let is_default = datum_text(&row[0]).eq_ignore_ascii_case(coll);
                            row[3] = Datum::Bytes(if is_default {
                                b"Yes".to_vec()
                            } else {
                                Vec::new()
                            });
                        }
                        row.into_iter().collect()
                    })
                    .filter(|row| show_like_ok(&datum_text(&row[0]), self.stmt.pattern.as_deref()))
                    .collect();
            }
            ShowStmtKind::OpenTables => {
                self.schema = vec![
                    "Database".to_string(),
                    "Table".to_string(),
                    "In_use".to_string(),
                    "Name_locked".to_string(),
                ];
                self.rows = Vec::new();
            }
            ShowStmtKind::Errors => {
                self.schema = vec![
                    "Level".to_string(),
                    "Code".to_string(),
                    "Message".to_string(),
                ];
                self.rows = Vec::new();
            }
            ShowStmtKind::Builtins => {
                self.schema = vec!["Supported_builtin_functions".to_string()];
                self.rows = BUILTIN_FUNCTIONS
                    .iter()
                    .map(|name| vec![Datum::Bytes(name.as_bytes().to_vec())])
                    .collect();
            }
            ShowStmtKind::TableStatus => {
                let db = self
                    .stmt
                    .db_name
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| self.current_db.clone());
                if db.is_empty() {
                    return Err(Error::new(ERR_NO_DB, "No database selected"));
                }
                if is.schema_by_name(&db).is_none() {
                    return Err(Error::new(ERR_BAD_DB, format!("Unknown database '{db}'")));
                }
                self.schema = vec![
                    "Name".to_string(),
                    "Engine".to_string(),
                    "Version".to_string(),
                    "Row_format".to_string(),
                    "Rows".to_string(),
                    "Avg_row_length".to_string(),
                    "Data_length".to_string(),
                    "Max_data_length".to_string(),
                    "Index_length".to_string(),
                    "Data_free".to_string(),
                    "Auto_increment".to_string(),
                    "Create_time".to_string(),
                    "Update_time".to_string(),
                    "Check_time".to_string(),
                    "Collation".to_string(),
                    "Checksum".to_string(),
                    "Create_options".to_string(),
                    "Comment".to_string(),
                ];
                self.rows = is
                    .schema_tables(&db)
                    .into_iter()
                    .filter(|t| show_like_ok(t.name.o(), self.stmt.pattern.as_deref()))
                    .map(|t| {
                        let table_stats = is.stats().and_then(|h| h.table(&db, t.name.o()));
                        let (row_count, avg_row_length, data_length, index_length) = if t.is_view()
                        {
                            (0, 0, 0, 0)
                        } else {
                            sealdb_infoschema::tables::estimate_row_lengths(t, table_stats.as_ref())
                        };
                        let auto_increment = if t.columns.iter().any(|c| c.auto_increment) {
                            let next = self.domain.peek_auto_id(t.id);
                            if next > 0 {
                                Datum::I64(next as i64 + 1)
                            } else {
                                Datum::Null
                            }
                        } else {
                            Datum::Null
                        };
                        let create_options = if t.partition.is_some() {
                            "partitioned"
                        } else {
                            ""
                        };
                        let collate = if t.collate.is_empty() {
                            "utf8mb4_bin"
                        } else {
                            t.collate.as_str()
                        };
                        vec![
                            Datum::Bytes(t.name.o().as_bytes().to_vec()),
                            Datum::Bytes(b"InnoDB".to_vec()),
                            Datum::I64(10),
                            Datum::Bytes(b"Compact".to_vec()),
                            Datum::I64(row_count as i64),
                            Datum::I64(avg_row_length as i64),
                            Datum::I64(data_length as i64),
                            Datum::I64(0),
                            Datum::I64(index_length as i64),
                            Datum::I64(0),
                            auto_increment,
                            Datum::I64(1),
                            Datum::Null,
                            Datum::Null,
                            Datum::Bytes(collate.as_bytes().to_vec()),
                            Datum::Bytes(Vec::new()),
                            Datum::Bytes(create_options.as_bytes().to_vec()),
                            Datum::Bytes(t.comment.as_bytes().to_vec()),
                        ]
                    })
                    .collect();
            }
            ShowStmtKind::DdlJobs => {
                self.schema = [
                    "JOB_ID",
                    "DB_NAME",
                    "TABLE_NAME",
                    "JOB_TYPE",
                    "SCHEMA_STATE",
                    "SCHEMA_ID",
                    "TABLE_ID",
                    "ROW_COUNT",
                    "CREATE_TIME",
                    "START_TIME",
                    "END_TIME",
                    "STATE",
                    "COMMENTS",
                ]
                .iter()
                .map(|column| column.to_string())
                .collect();
                let limit = self
                    .stmt
                    .column
                    .as_deref()
                    .and_then(|value| value.parse::<usize>().ok());
                let mut jobs = self.domain.ddl_jobs();
                if let Some(limit) = limit {
                    jobs.truncate(limit);
                }
                self.rows = jobs
                    .into_iter()
                    .map(|job| {
                        let schema_id = is
                            .schema_by_name(&job.schema_name)
                            .map(|schema| schema.id)
                            .unwrap_or(0);
                        let table_info = is.table_by_name(&job.schema_name, &job.table_name);
                        let table_id = table_info.as_ref().map(|table| table.id).unwrap_or(0);
                        let row_count = table_info
                            .as_ref()
                            .map(|table| self.table_row_count(&job.schema_name, table))
                            .unwrap_or(0);
                        let create_time = job.create_time.or(job.start_time).unwrap_or(0);
                        vec![
                            Datum::I64(job.id),
                            Datum::Bytes(job.schema_name.into_bytes()),
                            Datum::Bytes(job.table_name.into_bytes()),
                            Datum::Bytes(job.tp.into_bytes()),
                            Datum::Bytes(job.schema_state.as_str().as_bytes().to_vec()),
                            Datum::I64(schema_id),
                            Datum::I64(table_id),
                            Datum::I64(row_count),
                            Datum::I64(create_time),
                            Datum::U64(job.start_time.unwrap_or(0) as u64),
                            Datum::U64(job.end_time.unwrap_or(0) as u64),
                            Datum::Bytes(job.state.as_str().as_bytes().to_vec()),
                            Datum::Bytes(job.query.into_bytes()),
                        ]
                    })
                    .collect();
            }
            ShowStmtKind::Bindings => {
                self.schema = [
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
                ]
                .iter()
                .map(|column| column.to_string())
                .collect();
                self.rows = self
                    .domain
                    .bind_handle()
                    .all_bindings()
                    .into_iter()
                    .filter(|b| !b.global && b.status != "deleted")
                    .map(|b| {
                        vec![
                            Datum::Bytes(b.normalized_sql.into_bytes()),
                            Datum::Bytes(b.display_bind_sql.into_bytes()),
                            Datum::Bytes(b.db.into_bytes()),
                            Datum::Bytes(b.status.into_bytes()),
                            Datum::Bytes(b.create_time.into_bytes()),
                            Datum::Bytes(b.update_time.into_bytes()),
                            Datum::Bytes(b.charset.into_bytes()),
                            Datum::Bytes(b.collation.into_bytes()),
                            Datum::Bytes(b.source.into_bytes()),
                            Datum::Bytes(b.sql_digest.into_bytes()),
                            Datum::Bytes(b.plan_digest.into_bytes()),
                        ]
                    })
                    .collect();
            }
            ShowStmtKind::StatsLocked => {
                self.schema = vec![
                    "Db_name".to_string(),
                    "Table_name".to_string(),
                    "Partition_name".to_string(),
                    "Status".to_string(),
                ];
                let stats = self.domain.stats();
                let locked: std::collections::HashSet<i64> =
                    stats.locked_ids().into_iter().collect();
                // TiDB reports the locked table / partition ids in table-id
                // order; a partitioned table locked as a whole shows up as
                // `global` under dynamic partition pruning.
                let mut rows: Vec<(i64, String, String, String)> = Vec::new();
                for db in is.all_schemas() {
                    let db_name = db.name.o().to_string();
                    if db_name.eq_ignore_ascii_case("information_schema")
                        || db_name.eq_ignore_ascii_case("mysql")
                    {
                        continue;
                    }
                    for table in is.schema_tables(&db_name) {
                        let table_name = table.name.o().to_string();
                        match table.partition.as_ref() {
                            Some(partition) => {
                                if locked.contains(&table.id) {
                                    rows.push((
                                        table.id,
                                        db_name.clone(),
                                        table_name.clone(),
                                        "global".to_string(),
                                    ));
                                }
                                for definition in &partition.definitions {
                                    if locked.contains(&definition.id) {
                                        rows.push((
                                            definition.id,
                                            db_name.clone(),
                                            table_name.clone(),
                                            definition.name.o().to_string(),
                                        ));
                                    }
                                }
                            }
                            None => {
                                if locked.contains(&table.id) {
                                    rows.push((
                                        table.id,
                                        db_name.clone(),
                                        table_name,
                                        String::new(),
                                    ));
                                }
                            }
                        }
                    }
                }
                rows.sort_by_key(|(id, _, _, _)| *id);
                self.rows = rows
                    .into_iter()
                    .map(|(_, db, table, partition)| {
                        vec![
                            Datum::Bytes(db.into_bytes()),
                            Datum::Bytes(table.into_bytes()),
                            Datum::Bytes(partition.into_bytes()),
                            Datum::Bytes(b"locked".to_vec()),
                        ]
                    })
                    .collect();
            }
            ShowStmtKind::StatsTopN => {
                self.schema = vec![
                    "Db_name".to_string(),
                    "Table_name".to_string(),
                    "Partition_name".to_string(),
                    "Column_name".to_string(),
                    "Is_index".to_string(),
                    "Value".to_string(),
                    "Count".to_string(),
                ];
                let stats = self.domain.stats();
                let mut rows = Vec::new();
                for db in is.all_schemas() {
                    let db_name = db.name.o().to_string();
                    if db_name.eq_ignore_ascii_case("information_schema")
                        || db_name.eq_ignore_ascii_case("mysql")
                    {
                        continue;
                    }
                    for table in is.schema_tables(&db_name) {
                        let table_name = table.name.o().to_string();
                        let Some(table_stats) = stats.raw_table(&db_name, &table_name) else {
                            continue;
                        };
                        for (column_name, column) in &table_stats.columns {
                            let Some(topn) = column.topn.as_ref() else {
                                continue;
                            };
                            for (value, count) in &topn.items {
                                rows.push(vec![
                                    Datum::Bytes(db_name.as_bytes().to_vec()),
                                    Datum::Bytes(table_name.as_bytes().to_vec()),
                                    Datum::Bytes(Vec::new()),
                                    Datum::Bytes(column_name.as_bytes().to_vec()),
                                    Datum::I64(0),
                                    Datum::Bytes(value.as_bytes().to_vec()),
                                    Datum::I64(*count as i64),
                                ]);
                            }
                        }
                        for (index_name, index_stats) in &table_stats.indices {
                            let index_info = table
                                .indices
                                .iter()
                                .find(|index| index.name.o().eq_ignore_ascii_case(index_name));
                            for (value, count) in &index_stats.topn {
                                let rendered = index_info
                                    .map(|index| stats_index_value(value, index, table))
                                    .unwrap_or_else(|| String::from_utf8_lossy(value).into_owned());
                                rows.push(vec![
                                    Datum::Bytes(db_name.as_bytes().to_vec()),
                                    Datum::Bytes(table_name.as_bytes().to_vec()),
                                    Datum::Bytes(Vec::new()),
                                    Datum::Bytes(index_name.as_bytes().to_vec()),
                                    Datum::I64(1),
                                    Datum::Bytes(rendered.into_bytes()),
                                    Datum::I64(*count as i64),
                                ]);
                            }
                        }
                    }
                }
                self.rows = rows;
                self.apply_where_filter()?;
            }
            ShowStmtKind::StatsBuckets => {
                self.schema = [
                    "Db_name",
                    "Table_name",
                    "Partition_name",
                    "Column_name",
                    "Is_index",
                    "Bucket_id",
                    "Count",
                    "Repeats",
                    "Lower_Bound",
                    "Upper_Bound",
                    "Ndv",
                ]
                .iter()
                .map(|name| (*name).to_string())
                .collect();
                let stats = self.domain.stats();
                let mut rows = Vec::new();
                for db in is.all_schemas() {
                    let db_name = db.name.o().to_string();
                    if db_name.eq_ignore_ascii_case("information_schema")
                        || db_name.eq_ignore_ascii_case("mysql")
                    {
                        continue;
                    }
                    for table in is.schema_tables(&db_name) {
                        let table_name = table.name.o().to_string();
                        let Some(table_stats) = stats.raw_table(&db_name, &table_name) else {
                            continue;
                        };
                        match table.partition.as_ref().filter(|part| part.enable) {
                            Some(part) => {
                                push_stats_bucket_rows(
                                    &mut rows,
                                    &db_name,
                                    &table_name,
                                    "global",
                                    table,
                                    &table_stats.columns,
                                    &table_stats.indices,
                                    true,
                                );
                                for def in &part.definitions {
                                    let partition_name = def.name.o().to_string();
                                    let partition_stats = table_stats
                                        .partitions
                                        .iter()
                                        .find(|stats| stats.id == def.id);
                                    let empty_columns = Vec::new();
                                    let empty_indices = Vec::new();
                                    push_stats_bucket_rows(
                                        &mut rows,
                                        &db_name,
                                        &table_name,
                                        &partition_name,
                                        table,
                                        partition_stats
                                            .map(|stats| &stats.columns)
                                            .unwrap_or(&empty_columns),
                                        partition_stats
                                            .map(|stats| &stats.indices)
                                            .unwrap_or(&empty_indices),
                                        false,
                                    );
                                }
                            }
                            None => push_stats_bucket_rows(
                                &mut rows,
                                &db_name,
                                &table_name,
                                "",
                                table,
                                &table_stats.columns,
                                &table_stats.indices,
                                true,
                            ),
                        }
                    }
                }
                self.rows = rows;
                self.apply_where_filter()?;
            }
            ShowStmtKind::StatsHistograms => {
                self.schema = STATS_HISTOGRAMS_COLUMNS
                    .iter()
                    .map(|name| (*name).to_string())
                    .collect();
                let stats = self.domain.stats();
                let mut rows = Vec::new();
                for db in is.all_schemas() {
                    let db_name = db.name.o().to_string();
                    if db_name.eq_ignore_ascii_case("information_schema")
                        || db_name.eq_ignore_ascii_case("mysql")
                    {
                        continue;
                    }
                    for table in is.schema_tables(&db_name) {
                        let table_name = table.name.o().to_string();
                        let Some(table_stats) = stats.raw_table(&db_name, &table_name) else {
                            continue;
                        };
                        match table.partition.as_ref().filter(|part| part.enable) {
                            // A partitioned table reports its global statistics
                            // under the pseudo partition `global`, then one
                            // block per partition definition.
                            Some(part) => {
                                push_stats_histogram_rows(
                                    &mut rows,
                                    &db_name,
                                    &table_name,
                                    "global",
                                    table,
                                    table_stats.count,
                                    table_stats.updated_at,
                                    &table_stats.columns,
                                    &table_stats.indices,
                                    true,
                                );
                                for def in &part.definitions {
                                    let partition_name = def.name.o().to_string();
                                    let partition_stats = table_stats
                                        .partitions
                                        .iter()
                                        .find(|stats| stats.id == def.id);
                                    let empty_columns = Vec::new();
                                    let empty_indices = Vec::new();
                                    let partition_count = table_stats
                                        .part_counts
                                        .iter()
                                        .find(|(id, _)| *id == def.id)
                                        .map(|(_, count)| *count)
                                        .unwrap_or(0);
                                    push_stats_histogram_rows(
                                        &mut rows,
                                        &db_name,
                                        &table_name,
                                        &partition_name,
                                        table,
                                        partition_count,
                                        table_stats.updated_at,
                                        partition_stats
                                            .map(|stats| &stats.columns)
                                            .unwrap_or(&empty_columns),
                                        partition_stats
                                            .map(|stats| &stats.indices)
                                            .unwrap_or(&empty_indices),
                                        // A special global index has no
                                        // per-partition statistics record.
                                        false,
                                    );
                                }
                            }
                            None => push_stats_histogram_rows(
                                &mut rows,
                                &db_name,
                                &table_name,
                                "",
                                table,
                                table_stats.count,
                                table_stats.updated_at,
                                &table_stats.columns,
                                &table_stats.indices,
                                true,
                            ),
                        }
                    }
                }
                self.rows = rows;
                self.apply_where_filter()?;
            }
            ShowStmtKind::Engines => {
                self.schema = [
                    "Engine",
                    "Support",
                    "Comment",
                    "Transactions",
                    "XA",
                    "Savepoints",
                ]
                .iter()
                .map(|column| column.to_string())
                .collect();
                self.rows = vec![vec![
                    Datum::Bytes(b"InnoDB".to_vec()),
                    Datum::Bytes(b"DEFAULT".to_vec()),
                    Datum::Bytes(
                        b"Supports transactions, row-level locking, and foreign keys".to_vec(),
                    ),
                    Datum::Bytes(b"YES".to_vec()),
                    Datum::Bytes(b"YES".to_vec()),
                    Datum::Bytes(b"YES".to_vec()),
                ]];
            }
            ShowStmtKind::MasterStatus => {
                self.schema = [
                    "File",
                    "Position",
                    "Binlog_Do_DB",
                    "Binlog_Ignore_DB",
                    "Executed_Gtid_Set",
                ]
                .iter()
                .map(|column| column.to_string())
                .collect();
                self.rows = vec![vec![
                    Datum::Bytes(b"tidb-binlog".to_vec()),
                    Datum::I64(0),
                    Datum::Bytes(Vec::new()),
                    Datum::Bytes(Vec::new()),
                    Datum::Bytes(Vec::new()),
                ]];
            }
            ShowStmtKind::Privileges => {
                self.schema = ["Privilege", "Context", "Comment"]
                    .iter()
                    .map(|column| column.to_string())
                    .collect();
                self.rows = SHOW_PRIVILEGES
                    .iter()
                    .map(|(privilege, context, comment)| {
                        vec![
                            Datum::Bytes(privilege.as_bytes().to_vec()),
                            Datum::Bytes(context.as_bytes().to_vec()),
                            Datum::Bytes(comment.as_bytes().to_vec()),
                        ]
                    })
                    .collect();
            }
            ShowStmtKind::Warnings => {
                self.schema = vec![
                    "Level".to_string(),
                    "Code".to_string(),
                    "Message".to_string(),
                ];
                self.rows = Vec::new();
            }
            ShowStmtKind::NextRowId => {
                let table = self
                    .stmt
                    .table
                    .as_ref()
                    .ok_or_else(|| Error::new(ERR_NO_SUCH_TABLE, "missing table name"))?;
                let (schema, name) = resolve_table(table, &self.current_db)?;
                let info = is.table_by_name(&schema, &name).ok_or_else(|| {
                    Error::new(
                        ERR_NO_SUCH_TABLE,
                        format!("Table '{schema}.{name}' doesn't exist"),
                    )
                })?;
                self.schema = vec![
                    "DB_NAME".to_string(),
                    "TABLE_NAME".to_string(),
                    "COLUMN_NAME".to_string(),
                    "NEXT_GLOBAL_ROW_ID".to_string(),
                    "ID_TYPE".to_string(),
                ];
                // Allocators hand out from the last persisted high-water mark.
                let next = if info.columns.iter().any(|c| c.auto_random.is_some()) {
                    i128::from(self.domain.peek_auto_random(info.id)) + 1
                } else {
                    self.domain.peek_auto_id(info.id) + 1
                };
                // A `BIGINT UNSIGNED` allocator can sit past `i64::MAX`.
                let next = match i64::try_from(next) {
                    Ok(v) => Datum::I64(v),
                    Err(_) => Datum::U64(u64::try_from(next).unwrap_or(u64::MAX)),
                };
                // Session temporary tables live under the reserved schema but
                // belong to the database they shadow.
                let display_db = if schema.eq_ignore_ascii_case("__sealdb_temporary") {
                    self.current_db.as_str()
                } else {
                    schema.as_str()
                };
                let row = |column: &str, value: Datum, id_type: &str| {
                    vec![
                        Datum::Bytes(display_db.as_bytes().to_vec()),
                        Datum::Bytes(name.as_bytes().to_vec()),
                        Datum::Bytes(column.as_bytes().to_vec()),
                        value,
                        Datum::Bytes(id_type.as_bytes().to_vec()),
                    ]
                };
                if let Some(col) = info.columns.iter().find(|c| c.auto_random.is_some()) {
                    // AUTO_RANDOM owns the clustered handle allocator.
                    self.rows = vec![row(col.name.o(), next.clone(), "AUTO_RANDOM")];
                } else if let Some(col) = info.columns.iter().find(|c| c.auto_increment) {
                    // TiDB owns the `_tidb_rowid` allocator for regular tables
                    // and reports the column's own `AUTO_INCREMENT` allocator
                    // separately; a temporary table has a single session-local
                    // allocator, so only `_TIDB_ROWID` shows up.
                    if schema.eq_ignore_ascii_case("__sealdb_temporary") {
                        self.rows = vec![row(col.name.o(), next.clone(), "_TIDB_ROWID")];
                    } else {
                        self.rows = vec![
                            row(col.name.o(), next.clone(), "_TIDB_ROWID"),
                            row(col.name.o(), Datum::I64(1), "AUTO_INCREMENT"),
                        ];
                    }
                } else {
                    self.rows = vec![row("_tidb_rowid", next.clone(), "_TIDB_ROWID")];
                }
            }
            // Variable values live in the session; `Session::execute_one`
            // materializes `SHOW VARIABLES` before planning. Keep the match
            // exhaustive with the same column layout.
            ShowStmtKind::Variables => {
                self.schema = vec!["Variable_name".to_string(), "Value".to_string()];
                self.rows = Vec::new();
            }
        }
        Ok(())
    }

    fn next(&mut self) -> Result<Option<Chunk>> {
        if self.emitted {
            return Ok(None);
        }
        self.emitted = true;
        let mut chunk = Chunk::new(self.schema.len(), self.rows.len());
        for row in self.rows.drain(..) {
            chunk.append_row(row);
        }
        Ok(Some(chunk))
    }

    fn close(&mut self) -> Result<()> {
        Ok(())
    }

    fn schema(&self) -> &[String] {
        &self.schema
    }
}

fn column_row(info: &TableInfo, col: &ColumnInfo, full: bool) -> Vec<Datum> {
    // MySQL NotNullFlag — `DESCRIBE` reports `NO` for columns that reject NULL.
    const NOT_NULL_FLAG: u32 = 1;
    let type_name = col.field_type.type_name();
    let mut row = vec![
        Datum::Bytes(col.name.o().as_bytes().to_vec()),
        Datum::Bytes(type_name.clone().into_bytes()),
    ];
    if full {
        let collation = if type_name.starts_with("varchar") || type_name.starts_with("char") {
            Datum::Bytes(b"utf8mb4_bin".to_vec())
        } else {
            Datum::Null
        };
        row.push(collation);
    }
    let default = match col.default_expr.as_deref() {
        Some(text) => Datum::Bytes(default_display(text).into_bytes()),
        None => Datum::Null,
    };
    // `PRI` for a PRIMARY KEY member, else `UNI` / `MUL` for the first column
    // of a unique / non-unique secondary index (MySQL `Field::Key`).
    let in_index =
        |idx: &sealdb_meta::IndexInfo| idx.columns.first().is_some_and(|c| c.offset == col.offset);
    // MySQL flags every member of a PRIMARY KEY with `PRI`, but only the
    // first column of a secondary key with `UNI` / `MUL`.
    let in_primary =
        |idx: &sealdb_meta::IndexInfo| idx.columns.iter().any(|c| c.offset == col.offset);
    let key = if info
        .indices
        .iter()
        .any(|idx| idx.primary && in_primary(idx))
    {
        "PRI"
    } else if info.indices.iter().any(|idx| idx.unique && in_index(idx)) {
        "UNI"
    } else if info.indices.iter().any(|idx| !idx.primary && in_index(idx)) {
        "MUL"
    } else {
        ""
    };
    let null = if col.field_type.flag & NOT_NULL_FLAG != 0 {
        "NO"
    } else {
        "YES"
    };
    // MySQL `Field::Extra`: generated columns are flagged and may not be
    // written; a parenthesized `DEFAULT (expr)` reports `DEFAULT_GENERATED`.
    let extra = match col.generated_expr {
        Some(_) if col.generated_stored => "STORED GENERATED",
        Some(_) => "VIRTUAL GENERATED",
        None if col.default_is_expr
            || col
                .default_expr
                .as_deref()
                .is_some_and(|expr| expr.trim_start().starts_with('(')) =>
        {
            "DEFAULT_GENERATED"
        }
        None => "",
    };
    row.extend([
        Datum::Bytes(null.as_bytes().to_vec()),
        Datum::Bytes(key.as_bytes().to_vec()),
        default,
        Datum::Bytes(extra.as_bytes().to_vec()),
    ]);
    if full {
        row.push(Datum::Bytes(b"select,insert,update,references".to_vec()));
        row.push(Datum::Bytes(Vec::new()));
    }
    row
}

/// DESCRIBE `Default` cell: string literals lose their quotes.
fn default_display(text: &str) -> String {
    let t = text.trim();
    if t.len() >= 2 && t.starts_with('\'') && t.ends_with('\'') {
        return t[1..t.len() - 1].replace("''", "'");
    }
    t.to_string()
}

fn render_create_sequence(info: &TableInfo) -> String {
    let seq = info.sequence.as_ref().expect("sequence info");
    let mut out = format!(
        "CREATE SEQUENCE `{}` start with {} minvalue {} maxvalue {} increment by {} ",
        info.name.o(),
        seq.start,
        seq.min_value,
        seq.max_value,
        seq.increment
    );
    if seq.cache {
        out.push_str(&format!("cache {} ", seq.cache_value));
    } else {
        out.push_str("nocache ");
    }
    out.push_str(if seq.cycle { "cycle " } else { "nocycle " });
    out.push_str("ENGINE=InnoDB");
    if !seq.comment.is_empty() {
        out.push_str(&format!(" COMMENT='{}'", seq.comment.replace('\'', "''")));
    }
    out
}

/// `SHOW CREATE TABLE information_schema.<view>`: TiDB builds system views as
/// real meta from `pkg/infoschema/tables.go` column info, so the DDL lists the
/// catalog layout with `DEFAULT NULL` on nullable columns.
fn render_create_system_view(table: &str) -> Option<String> {
    let columns = sealdb_infoschema::tables::virtual_columns(table);
    let types = sealdb_infoschema::system_view::system_view_columns(table)?;
    if columns.len() != types.len() {
        return None;
    }
    let mut out = format!("CREATE TABLE `{}` (\n", table.to_ascii_uppercase());
    let lines: Vec<String> = columns
        .iter()
        .zip(types)
        .map(|(column, (sql_type, nullable))| {
            format!(
                "  `{column}` {sql_type}{}",
                if *nullable {
                    " DEFAULT NULL"
                } else {
                    " NOT NULL"
                }
            )
        })
        .collect();
    out.push_str(&lines.join(",\n"));
    out.push_str("\n) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin");
    Some(out)
}

/// TiDB `SHOW CREATE TABLE` prints a literal default with
/// `format.OutputFormat`, which escapes `\0`, `'`, `\n`, `\r` and `\` again.
/// The stored default keeps the SQL literal spelling, so decode it to the
/// runtime value first, then re-escape it the way TiDB does.
fn format_show_literal_default(literal: &str) -> String {
    let raw = literal.trim();
    let Some(inner) = raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) else {
        return raw.to_string();
    };
    let mut value = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some('0') => value.push('\0'),
                Some('b') => value.push('\x08'),
                Some('n') => value.push('\n'),
                Some('r') => value.push('\r'),
                Some('t') => value.push('\t'),
                Some('Z') => value.push('\x1a'),
                Some('\\') => value.push('\\'),
                Some('\'') => value.push('\''),
                Some('"') => value.push('"'),
                Some(other) => {
                    value.push('\\');
                    value.push(other);
                }
                None => value.push('\\'),
            },
            '\'' if chars.peek() == Some(&'\'') => {
                chars.next();
                value.push('\'');
            }
            other => value.push(other),
        }
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        match ch {
            '\0' => out.push_str("\\0"),
            '\'' => out.push_str("''"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\\' => out.push_str("\\\\"),
            other => out.push(other),
        }
    }
    out.push('\'');
    out
}

fn render_create_table(info: &TableInfo, next_auto_id: Option<i128>, schema: &str) -> String {
    // MySQL NotNullFlag — omit DEFAULT NULL when set.
    const NOT_NULL_FLAG: u32 = 1;
    let mut cols: Vec<String> = info
        .columns
        .iter()
        .filter(|col| !col.hidden)
        .map(|col| {
            let mut line = format!("  `{}` {}", col.name.o(), col.field_type.type_name());
            // TiDB prints a column's charset/collation only when it differs from
            // the table default. An equal collation still prints when it is not
            // the charset's default collation (TiDB `GetDefaultCollation`).
            let ft = &col.field_type;
            if ft.is_character_type()
                && (ft.charset != "binary"
                    || matches!(
                        ft.tp,
                        sealdb_types::field_type::TYPE_ENUM | sealdb_types::field_type::TYPE_SET
                    ))
            {
                if !ft.charset.is_empty() && !ft.charset.eq_ignore_ascii_case(&info.charset) {
                    line.push_str(&format!(" CHARACTER SET {}", ft.charset));
                    if !ft.collate.is_empty() {
                        line.push_str(&format!(" COLLATE {}", ft.collate));
                    }
                } else if !ft.collate.is_empty() {
                    let charset_default =
                        sealdb_parser::charset::Collation::default_for_charset(&ft.charset).name;
                    if !ft.collate.eq_ignore_ascii_case(&info.collate)
                        || !ft.collate.eq_ignore_ascii_case(&charset_default)
                    {
                        line.push_str(&format!(" COLLATE {}", ft.collate));
                    }
                }
            }
            // TiDB prints the generation expression in place of DEFAULT.
            if let Some(expr) = &col.generated_expr {
                line.push_str(&format!(
                    " GENERATED ALWAYS AS ({expr}) {}",
                    if col.generated_stored {
                        "STORED"
                    } else {
                        "VIRTUAL"
                    }
                ));
                if col.field_type.flag & NOT_NULL_FLAG != 0 {
                    line.push_str(" NOT NULL");
                }
                if let Some(comment) = &col.comment {
                    line.push_str(&format!(" COMMENT '{}'", comment.replace('\'', "''")));
                }
                return line;
            }
            if col.field_type.flag & NOT_NULL_FLAG != 0 {
                line.push_str(" NOT NULL");
            }
            if col.auto_increment {
                line.push_str(" AUTO_INCREMENT");
            }
            if let Some(default) = &col.default_expr {
                // A NOT NULL column has no implicit `DEFAULT NULL` to print.
                if !(default.eq_ignore_ascii_case("null")
                    && col.field_type.flag & NOT_NULL_FLAG != 0)
                {
                    if default.eq_ignore_ascii_case("CURRENT_DATE") {
                        line.push_str(" DEFAULT (CURRENT_DATE)");
                    } else {
                        let rendered = qualify_sequence_default(default, schema);
                        // A function-call default prints parenthesized: TiDB stores
                        // the bare body and wraps it in `DEFAULT (…)`.
                        if col.default_is_expr && !rendered.trim_start().starts_with('(') {
                            line.push_str(&format!(" DEFAULT ({rendered})"));
                        } else {
                            // TiDB prints a literal default through
                            // `format.OutputFormat`: the value is quoted and
                            // backslashes / quotes are escaped again.
                            let rendered = if rendered.trim_start().starts_with('\'') {
                                format_show_literal_default(&rendered)
                            } else {
                                rendered
                            };
                            line.push_str(&format!(" DEFAULT {rendered}"));
                        }
                    }
                }
            } else if col.field_type.flag & NOT_NULL_FLAG == 0 && !col.no_default {
                // TiDB spells the implicit NULL of a timestamp column out only
                // when it also has no default (`timestamp NULL DEFAULT NULL`).
                if col.field_type.tp == sealdb_types::field_type::TYPE_TIMESTAMP {
                    line.push_str(" NULL");
                }
                line.push_str(" DEFAULT NULL");
            }
            if let Some(on_update) = &col.on_update_expr {
                line.push_str(&format!(" ON UPDATE {on_update}"));
            }
            if let Some(bits) = col.auto_random {
                match col.auto_random_range {
                    Some(range) if range != 0 && range != 64 => {
                        line.push_str(&format!(" /*T![auto_rand] AUTO_RANDOM({bits}, {range}) */"));
                    }
                    _ => {
                        line.push_str(&format!(" /*T![auto_rand] AUTO_RANDOM({bits}) */"));
                    }
                }
            }
            if let Some(comment) = &col.comment {
                line.push_str(&format!(" COMMENT '{}'", comment.replace('\'', "''")));
            }
            line
        })
        .collect();
    // TiDB `SHOW CREATE TABLE` walks `TableInfo.Indices` in stored order: a
    // NONCLUSTERED PRIMARY KEY prints wherever it was created (in the CREATE
    // TABLE declaration, or last after a later `ALTER … ADD PRIMARY KEY`).
    let mut key_lines: Vec<String> = Vec::new();
    for idx in &info.indices {
        let key = if idx.primary {
            "PRIMARY KEY"
        } else if idx.unique {
            "UNIQUE KEY"
        } else {
            "KEY"
        };
        let parts = idx
            .columns
            .iter()
            .map(|c| {
                if let Some(col) = info
                    .columns
                    .iter()
                    .find(|col| col.hidden && col.name.o().eq_ignore_ascii_case(c.name.o()))
                {
                    // Expression key part: TiDB prints the generating expression
                    // wrapped in an extra paren pair, with SQL keywords in
                    // lowercase (`cast(`c` as signed array)`).
                    return format!(
                        "({})",
                        lower_index_expr_keywords(
                            col.generated_expr.as_deref().unwrap_or_default()
                        )
                    );
                }
                // A prefix index prints its length right after the name
                // (`` `a`(10) ``), with no space before the paren. TiDB only
                // keeps the length while it still covers less than the whole
                // string column (`modify a int` / `char(9)` drop it).
                let prefix = info
                    .columns
                    .iter()
                    .find(|col| col.name.o().eq_ignore_ascii_case(c.name.o()))
                    .filter(|col| {
                        matches!(
                            col.field_type.tp,
                            sealdb_types::field_type::TYPE_STRING
                                | sealdb_types::field_type::TYPE_VARCHAR
                                | sealdb_types::field_type::TYPE_VAR_STRING
                                | sealdb_types::field_type::TYPE_BLOB
                                | sealdb_types::field_type::TYPE_TINY_BLOB
                                | sealdb_types::field_type::TYPE_MEDIUM_BLOB
                                | sealdb_types::field_type::TYPE_LONG_BLOB
                        ) && c.length > 0
                            // A LOB column (or any column without a declared
                            // length) always keeps its index prefix: the full
                            // value cannot be a key part.
                            && (col.field_type.flen > c.length || col.field_type.flen <= 0)
                    });
                match prefix {
                    Some(_) => format!("`{}`({})", c.name.o(), c.length),
                    None => format!("`{}`", c.name.o()),
                }
            })
            .collect::<Vec<_>>()
            .join(",");
        if idx.primary {
            // TiDB prints the PRIMARY KEY without an index name and annotates
            // how the key is stored (`/*T![clustered_index] … */`).
            let stored = if info.pk_is_clustered() {
                "CLUSTERED"
            } else {
                "NONCLUSTERED"
            };
            let primary_global = if idx.global {
                " /*T![global_index] GLOBAL */"
            } else {
                ""
            };
            key_lines.push(format!(
                "  PRIMARY KEY ({parts}) /*T![clustered_index] {stored} */{primary_global}"
            ));
            continue;
        }
        let predicate = idx
            .where_clause
            .as_ref()
            .map(|text| format!(" WHERE {text}"))
            .unwrap_or_default();
        // TiDB keeps the GLOBAL option behind a version comment so MySQL
        // clients ignore it.
        let global = if idx.global {
            " /*T![global_index] GLOBAL */"
        } else {
            ""
        };
        // `COMMENT '<text>'` prints after the key options (TiDB `IndexInfo`).
        let comment = if idx.comment.is_empty() {
            String::new()
        } else {
            format!(" COMMENT '{}'", idx.comment.replace('\'', "''"))
        };
        let hypo = if idx.hypo { " /* HYPO INDEX */" } else { "" };
        key_lines.push(format!(
            "  {key} `{}` ({parts}){global}{predicate}{comment}{hypo}",
            idx.name.o()
        ));
    }
    cols.extend(key_lines);
    // FOREIGN KEY constraints follow the keys (`CONSTRAINT `fk` FOREIGN KEY …`).
    for fk in &info.foreign_keys {
        let local = fk
            .cols
            .iter()
            .map(|c| format!("`{c}`"))
            .collect::<Vec<_>>()
            .join(",");
        let referenced = fk
            .ref_cols
            .iter()
            .map(|c| format!("`{c}`"))
            .collect::<Vec<_>>()
            .join(",");
        let on_delete = if fk.on_delete_cascade {
            " ON DELETE CASCADE"
        } else if fk.on_delete_set_null {
            " ON DELETE SET NULL"
        } else if fk.on_delete_restrict {
            " ON DELETE RESTRICT"
        } else {
            ""
        };
        let on_update = if fk.on_update_cascade {
            " ON UPDATE CASCADE"
        } else if fk.on_update_set_null {
            " ON UPDATE SET NULL"
        } else if fk.on_update_restrict {
            " ON UPDATE RESTRICT"
        } else {
            ""
        };
        let invalid = if fk.invalid {
            " /* FOREIGN KEY INVALID */"
        } else {
            ""
        };
        let ref_table = match &fk.ref_schema {
            Some(schema) => format!("`{schema}`.`{}`", fk.ref_table),
            None => format!("`{}`", fk.ref_table),
        };
        cols.push(format!(
            "  CONSTRAINT `{}` FOREIGN KEY ({local}) REFERENCES {ref_table} ({referenced}){on_delete}{on_update}{invalid}",
            fk.name
        ));
    }
    // CHECK constraints come last (`CONSTRAINT `x` CHECK ((…))`), with the
    // `NOT ENFORCED` flag behind a version comment.
    for check in &info.checks {
        let enforced = if check.enforced {
            ""
        } else {
            " /*!80016 NOT ENFORCED */"
        };
        cols.push(format!(
            "  CONSTRAINT `{}` CHECK (({})){enforced}",
            check.name, check.expr
        ));
    }
    let table_charset = if info.collate.is_empty() || info.collate.eq_ignore_ascii_case("binary") {
        format!("DEFAULT CHARSET={}", info.charset)
    } else {
        format!("DEFAULT CHARSET={} COLLATE={}", info.charset, info.collate)
    };
    let mut out = format!(
        "CREATE {}TABLE `{}` (\n{}\n) ENGINE=InnoDB {}",
        if info.temporary {
            if info.on_commit_delete_rows {
                "GLOBAL TEMPORARY "
            } else {
                "TEMPORARY "
            }
        } else {
            ""
        },
        info.name.o(),
        cols.join(",\n"),
        table_charset
    );
    // TiDB prints `AUTO_INCREMENT=<next id>` once the allocator handed out at
    // least one value (a fresh table omits the option).
    if let Some(last) = next_auto_id
        && last > 0
    {
        out.push_str(&format!(" AUTO_INCREMENT={}", last + 1));
    }
    if let Some(cache) = info.auto_id_cache {
        out.push_str(&format!(" /*T![auto_id_cache] AUTO_ID_CACHE={cache} */"));
    }
    if let Some(base) = info.auto_random_base
        && base > 1
    {
        out.push_str(&format!(" /*T![auto_rand_base] AUTO_RANDOM_BASE={base} */"));
    }
    if !info.comment.is_empty() {
        out.push_str(&format!(" COMMENT='{}'", info.comment.replace('\'', "''")));
    }
    if info.temporary && info.on_commit_delete_rows {
        out.push_str(" ON COMMIT DELETE ROWS");
    }
    // TiDB echoes the `AFFINITY` option as a TiDB-only comment directly after
    // the table options and before `PARTITION BY`.
    if info.has_affinity() {
        out.push_str(&format!(" /*T![affinity] AFFINITY='{}' */", info.affinity));
    }
    // TiDB echoes a cached table as a trailing comment
    // (`… COLLATE=utf8mb4_bin /* CACHED ON */`).
    if info.cached_table {
        out.push_str(" /* CACHED ON */");
    }
    // TiDB echoes the shard options as a TiDB-only comment at the end.
    let mut shard_opts = String::new();
    if info.shard_row_id_bits > 0 {
        shard_opts.push_str(&format!("SHARD_ROW_ID_BITS={}", info.shard_row_id_bits));
    }
    if info.pre_split_regions > 0 {
        if !shard_opts.is_empty() {
            shard_opts.push(' ');
        }
        shard_opts.push_str(&format!("PRE_SPLIT_REGIONS={}", info.pre_split_regions));
    }
    if !shard_opts.is_empty() {
        out.push_str(&format!(" /*T! {shard_opts} */"));
    }
    if let Some(ttl) = &info.ttl {
        let enable = if ttl.enable { "ON" } else { "OFF" };
        out.push_str(&format!(
            " /*T![ttl] TTL={} */ /*T![ttl] TTL_ENABLE='{enable}' */ /*T![ttl] TTL_JOB_INTERVAL='{}' */",
            ttl.expr, ttl.job_interval
        ));
    }
    if let Some(policy) = &info.placement_policy {
        out.push_str(&format!(" /*T![placement] PLACEMENT POLICY=`{policy}` */"));
    }
    if let Some(part) = &info.partition {
        out.push('\n');
        out.push_str(&render_partition_clause(part));
    }
    // `ANSI_QUOTES`: TiDB quotes every identifier with `"` instead of a
    // backtick in `SHOW CREATE TABLE`.
    if sealdb_expression::sql_mode_flag("ANSI_QUOTES") {
        out = out.replace('`', "\"");
    }
    // TiDB keeps backticks around partition-expression function arguments even
    // under `ANSI_QUOTES` (`UNIX_TIMESTAMP(`c`)`); those were marked with a
    // sentinel so they survive the blanket identifier replacement.
    out = out.replace('\u{1}', "`");
    out
}

/// HASH/KEY/RANGE/LIST partition key text: a plain column is printed
/// backticked (`HASH (`a`)`), a function call renders its name upper-case with
/// backticked column arguments (`RANGE (YEAR(`hired`))`).
fn partition_key_expr(expr: &str) -> String {
    let trimmed = expr.trim();
    let plain = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$'))
    };
    if plain(trimmed) {
        return format!("`{trimmed}`");
    }
    // `KEY (c1, c2, …)`: a comma list of plain columns.
    let parts: Vec<&str> = trimmed.split(',').map(str::trim).collect();
    if parts.len() > 1 && parts.iter().all(|p| plain(p)) {
        return parts
            .iter()
            .map(|p| format!("`{p}`"))
            .collect::<Vec<_>>()
            .join(",");
    }
    if let Some((name, args)) = trimmed.split_once('(')
        && trimmed.ends_with(')')
        && plain(name)
    {
        let inner = &args[..args.len() - 1];
        let rendered = if inner.split(',').all(|a| plain(a.trim())) {
            inner
                .split(',')
                .map(|a| format!("\u{1}{}\u{1}", a.trim()))
                .collect::<Vec<_>>()
                .join(",")
        } else {
            inner.to_string()
        };
        return format!("{}({rendered})", name.to_uppercase());
    }
    trimmed.to_string()
}

fn render_partition_clause(part: &sealdb_meta::PartitionInfo) -> String {
    use sealdb_meta::PartitionType;
    let key = if part.range_columns {
        let cols = part
            .columns
            .iter()
            .map(|c| format!("`{}`", c.o()))
            .collect::<Vec<_>>()
            .join(",");
        let keyword = if part.tp == PartitionType::List {
            "LIST COLUMNS"
        } else {
            "RANGE COLUMNS"
        };
        format!("{keyword}({cols})")
    } else {
        match part.tp {
            PartitionType::Range => format!("RANGE ({})", partition_key_expr(&part.expr)),
            PartitionType::Hash => format!("HASH ({})", partition_key_expr(&part.expr)),
            PartitionType::List => format!("LIST ({})", partition_key_expr(&part.expr)),
            PartitionType::Key => format!("KEY ({})", partition_key_expr(&part.expr)),
        }
    };
    if part.uniform && matches!(part.tp, PartitionType::Hash | PartitionType::Key) {
        return format!(
            "PARTITION BY {key} PARTITIONS {}",
            part.num.max(part.definitions.len() as u64)
        );
    }
    let mut defs = Vec::new();
    for def in &part.definitions {
        let mut piece = format!("PARTITION `{}`", def.name.o());
        if matches!(part.tp, PartitionType::Hash | PartitionType::Key)
            && def.less_than.is_empty()
            && def.in_values.is_empty()
            && !def.list_default
        {
            // HASH/KEY named partitions have no VALUES clause.
        } else if def.list_default
            && def.in_values.len() == 1
            && matches!(def.in_values[0], sealdb_meta::ListInEntry::Default)
        {
            piece.push_str(" DEFAULT");
        } else if !def.in_values.is_empty() {
            piece.push_str(&format!(
                " VALUES IN ({})",
                format_list_in_values(&def.in_values, part.range_columns)
            ));
        } else {
            let lt = def
                .less_than
                .iter()
                .map(|v| hex_if_non_print(v))
                .collect::<Vec<_>>()
                .join(",");
            piece.push_str(&format!(" VALUES LESS THAN ({lt})"));
        }
        if !def.comment.is_empty() {
            piece.push_str(&format!(" COMMENT '{}'", def.comment.replace('\'', "''")));
        }
        if let Some(policy) = &def.placement_policy {
            piece.push_str(&format!(" /*T![placement] PLACEMENT POLICY=`{policy}` */"));
        }
        defs.push(piece);
    }
    format!("PARTITION BY {key}\n({})", defs.join(",\n "))
}

/// TiDB `hexIfNonPrint`: partition bounds containing characters that cannot be
/// represented with a simple MySQL escape are printed as `0x…` hex literals.
fn hex_if_non_print(value: &str) -> String {
    if value.chars().all(|c| !c.is_control()) {
        return value.to_string();
    }
    let mut escaped = String::with_capacity(value.len());
    let mut printable = true;
    for c in value.chars() {
        match c {
            '\0' => escaped.push_str("\\0"),
            '\x07' => escaped.push_str("\\b"),
            '\t' => escaped.push_str("\\t"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\x1a' => escaped.push_str("\\Z"),
            other if !other.is_control() => escaped.push(other),
            _ => {
                printable = false;
                break;
            }
        }
    }
    if printable {
        return escaped;
    }
    let inner = if value.len() >= 2 && value.starts_with('\'') && value.ends_with('\'') {
        value[1..value.len() - 1]
            .replace("\\\\", "\\")
            .replace("''", "'")
    } else {
        value.to_string()
    };
    let mut out = String::from("0x");
    for b in inner.as_bytes() {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn format_list_in_values(entries: &[sealdb_meta::ListInEntry], list_columns: bool) -> String {
    entries
        .iter()
        .map(|e| format_list_in_entry(e, list_columns))
        .collect::<Vec<_>>()
        .join(",")
}

fn format_list_in_entry(entry: &sealdb_meta::ListInEntry, list_columns: bool) -> String {
    match entry {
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
    }
}

fn render_create_view(info: &TableInfo, view: &sealdb_meta::ViewInfo) -> String {
    // TiDB always prints the full output column list (explicit rename list or
    // the names derived from the view body).
    let cols = if info.columns.is_empty() {
        String::new()
    } else {
        let list = info
            .columns
            .iter()
            .map(|c| format!("`{}`", c.name.o()))
            .collect::<Vec<_>>()
            .join(", ");
        format!(" ({list})")
    };
    format!(
        "CREATE ALGORITHM={} DEFINER={} SQL SECURITY {} VIEW `{}`{} AS {}",
        view.algorithm,
        view.definer,
        view.security,
        info.name.o(),
        cols,
        view.select_stmt
    )
}

fn resolve_table(name: &TableName, current_db: &str) -> Result<(String, String)> {
    let (schema, table) = name.qualified(current_db);
    if schema.is_empty() {
        return Err(Error::new(ERR_NO_DB, "No database selected"));
    }
    Ok((schema, table))
}

/// TiDB SHOW LIKE header: `Tables_in_db (pat)` / `Database (pat)`.
fn show_column_header(base: &str, pattern: Option<&str>) -> String {
    match pattern {
        Some(pat) => format!("{base} ({pat})"),
        None => base.to_string(),
    }
}

/// TiDB `DESC tbl col` filters on the column name exactly (case-insensitive);
/// `SHOW COLUMNS … LIKE` matches the LIKE pattern instead.
fn show_column_visible(name: &str, column: Option<&str>, pattern: Option<&str>) -> bool {
    match column {
        Some(column) => name.eq_ignore_ascii_case(column),
        None => show_like_ok(name, pattern),
    }
}

/// TiDB `SHOW STATS_HISTOGRAMS` columns (`executor/show_stats.go`).
const STATS_HISTOGRAMS_COLUMNS: [&str; 15] = [
    "Db_name",
    "Table_name",
    "Partition_name",
    "Column_name",
    "Is_index",
    "Update_time",
    "Distinct_count",
    "Null_count",
    "Avg_col_size",
    "Correlation",
    "Load_status",
    "Total_mem_usage",
    "Hist_mem_usage",
    "Topn_mem_usage",
    "Cms_mem_usage",
];

/// One statistics block: the columns first, then every index. TiDB keeps a
/// plain index's statistics on its key column, so a missing (or placeholder)
/// index record is reported from the leading column's statistics.
#[allow(clippy::too_many_arguments)]
fn push_stats_histogram_rows(
    rows: &mut Vec<Vec<Datum>>,
    db: &str,
    table: &str,
    partition: &str,
    info: &TableInfo,
    row_count: u64,
    updated_at: i64,
    columns: &[(String, sealdb_statistics::ColumnStats)],
    indices: &[(String, sealdb_statistics::IndexStats)],
    include_special: bool,
) {
    for (name, column) in columns {
        let column_info = info
            .columns
            .iter()
            .find(|col| col.name.o().eq_ignore_ascii_case(name));
        let eval = column_info.map(|col| col.field_type.eval_type());
        let topn_mem = column
            .topn
            .as_ref()
            .map(|topn| {
                32 + topn
                    .items
                    .iter()
                    .map(|(value, _)| 32 + datum_encoded_size(value, eval))
                    .sum::<i64>()
            })
            .unwrap_or(0);
        let hist_mem = column_histogram_memory(column.histogram.as_ref(), eval);
        let cms_mem = column
            .cm_sketch
            .as_ref()
            .map(sealdb_statistics::cmsketch::CmSketch::memory_usage)
            .unwrap_or(0);
        let avg_col_size = column_info
            .map(|col| stats_avg_col_size(info, col, column, row_count))
            .unwrap_or(0.0);
        rows.push(stats_histogram_row(
            db,
            table,
            partition,
            name,
            0,
            updated_at,
            column.ndv,
            column.null_count,
            avg_col_size,
            column.correlation,
            hist_mem,
            topn_mem,
            cms_mem,
        ));
    }
    for index in &info.indices {
        if index.state != sealdb_meta::STATE_PUBLIC {
            continue;
        }
        let special = is_special_global_index(info, index);
        if special && !include_special {
            continue;
        }
        // A real index histogram (an expression index) carries its own encoded
        // keys; TiDB's `TopN` memory is 32 bytes per entry plus the slice.
        if let Some((_, stats)) = indices
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(index.name.o()))
            .filter(|(_, stats)| !stats.placeholder)
        {
            let topn_mem = 32
                + stats
                    .topn
                    .iter()
                    .map(|(key, _)| 32 + key.len() as i64)
                    .sum::<i64>();
            let hist_mem = index_histogram_memory(stats.histogram.as_ref());
            let cms_mem = stats
                .cm_sketch
                .as_ref()
                .map(sealdb_statistics::cmsketch::CmSketch::memory_usage)
                .unwrap_or(0);
            rows.push(stats_histogram_row(
                db,
                table,
                partition,
                index.name.o(),
                1,
                updated_at,
                stats.ndv,
                stats.null_count,
                0.0,
                0.0,
                hist_mem,
                topn_mem,
                cms_mem,
            ));
            continue;
        }
        // Fall back to the leading key column's statistics, exactly like a
        // planner estimate for a plain index.
        let Some(column) = index
            .columns
            .iter()
            .filter_map(|part| {
                info.columns
                    .iter()
                    .find(|col| !col.hidden && col.name.o().eq_ignore_ascii_case(part.name.o()))
                    .map(|col| (col, part.name.o()))
            })
            .find_map(|(col, name)| {
                columns
                    .iter()
                    .find(|(column_name, _)| column_name.eq_ignore_ascii_case(name))
                    .map(|(_, stats)| (col, stats))
            })
        else {
            continue;
        };
        let (column_info, column_stats) = column;
        let eval = column_info.field_type.eval_type();
        let topn_mem = column_stats
            .topn
            .as_ref()
            .map(|topn| {
                32 + topn
                    .items
                    .iter()
                    .map(|(value, _)| 32 + datum_encoded_size(value, Some(eval)))
                    .sum::<i64>()
            })
            .unwrap_or(0);
        let hist_mem = column_histogram_memory(column_stats.histogram.as_ref(), Some(eval));
        let cms_mem = column_stats
            .cm_sketch
            .as_ref()
            .map(sealdb_statistics::cmsketch::CmSketch::memory_usage)
            .unwrap_or(0);
        rows.push(stats_histogram_row(
            db,
            table,
            partition,
            index.name.o(),
            1,
            updated_at,
            column_stats.ndv,
            column_stats.null_count,
            0.0,
            0.0,
            hist_mem,
            topn_mem,
            cms_mem,
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn push_stats_bucket_rows(
    rows: &mut Vec<Vec<Datum>>,
    db: &str,
    table: &str,
    partition: &str,
    info: &TableInfo,
    columns: &[(String, sealdb_statistics::ColumnStats)],
    indices: &[(String, sealdb_statistics::IndexStats)],
    include_special: bool,
) {
    for (name, column) in columns {
        let Some(histogram) = column.histogram.as_ref() else {
            continue;
        };
        for (bucket_id, bucket) in histogram.buckets.iter().enumerate() {
            rows.push(vec![
                Datum::Bytes(db.as_bytes().to_vec()),
                Datum::Bytes(table.as_bytes().to_vec()),
                Datum::Bytes(partition.as_bytes().to_vec()),
                Datum::Bytes(name.as_bytes().to_vec()),
                Datum::I64(0),
                Datum::I64(bucket_id as i64),
                Datum::I64(bucket.count as i64),
                Datum::I64(bucket.repeats as i64),
                Datum::Bytes(bucket.lower.as_bytes().to_vec()),
                Datum::Bytes(bucket.upper.as_bytes().to_vec()),
                Datum::I64(0),
            ]);
        }
    }
    for index in &info.indices {
        if index.state != sealdb_meta::STATE_PUBLIC {
            continue;
        }
        let special = is_special_global_index(info, index);
        if special && !include_special {
            continue;
        }
        let Some((_, stats)) = indices
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(index.name.o()))
            .filter(|(_, stats)| !stats.placeholder)
        else {
            continue;
        };
        let Some(histogram) = stats.histogram.as_ref() else {
            continue;
        };
        for (bucket_id, bucket) in histogram.buckets.iter().enumerate() {
            let lower = stats_index_value(&bucket.lower, index, info);
            let upper = stats_index_value(&bucket.upper, index, info);
            rows.push(vec![
                Datum::Bytes(db.as_bytes().to_vec()),
                Datum::Bytes(table.as_bytes().to_vec()),
                Datum::Bytes(partition.as_bytes().to_vec()),
                Datum::Bytes(index.name.o().as_bytes().to_vec()),
                Datum::I64(1),
                Datum::I64(bucket_id as i64),
                Datum::I64(bucket.count as i64),
                Datum::I64(bucket.repeats as i64),
                Datum::Bytes(lower.into_bytes()),
                Datum::Bytes(upper.into_bytes()),
                Datum::I64(0),
            ]);
        }
    }
}

/// Decode the `codec.EncodeKey` bytes stored in an index TopN entry or
/// histogram bucket bound and render them the way TiDB's `SHOW STATS_TOPN`
/// / `SHOW STATS_BUCKETS` prints index keys.
fn stats_index_value(encoded: &[u8], index: &sealdb_meta::IndexInfo, table: &TableInfo) -> String {
    let mut rest = encoded;
    let mut parts = Vec::with_capacity(index.columns.len());
    for part in &index.columns {
        let column = table
            .columns
            .iter()
            .find(|column| column.name.o().eq_ignore_ascii_case(part.name.o()));
        let Some(column) = column else {
            return String::from_utf8_lossy(encoded).into_owned();
        };
        match decode_stats_index_datum(rest, &column.field_type) {
            Some((next, datum)) => {
                parts.push(datum.display());
                rest = next;
            }
            None => return String::from_utf8_lossy(encoded).into_owned(),
        }
    }
    if parts.len() == 1 {
        parts.pop().unwrap_or_default()
    } else {
        format!("({})", parts.join(", "))
    }
}

fn decode_stats_index_datum<'a>(
    rest: &'a [u8],
    field_type: &sealdb_types::FieldType,
) -> Option<(&'a [u8], Datum)> {
    let (&marker, mut rest) = rest.split_first()?;
    match marker {
        0x00 => Some((rest, Datum::Null)),
        0x01 => {
            if field_type.tp == sealdb_types::TYPE_BIT {
                // BIT columns are encoded as the raw big-endian bytes.
                return Some((&[], Datum::Bit(rest.to_vec())));
            }
            let (next, bytes) = sealdb_util::codec::decode_bytes(rest, false).ok()?;
            Some((next, Datum::Bytes(bytes)))
        }
        0x02 => {
            let bytes: [u8; 8] = rest.get(..8)?.try_into().ok()?;
            rest = &rest[8..];
            Some((rest, Datum::F64(f64::from_bits(u64::from_be_bytes(bytes)))))
        }
        0x03 => {
            let bytes: [u8; 8] = rest.get(..8)?.try_into().ok()?;
            rest = &rest[8..];
            let raw = u64::from_be_bytes(bytes) ^ 0x8000_0000_0000_0000;
            let value = raw as i64;
            if field_type.tp == sealdb_types::TYPE_ENUM {
                return Some((
                    rest,
                    Datum::Enum(sealdb_types::EnumValue::new(
                        field_type.enum_set_label(value as u64),
                        value as u64,
                    )),
                ));
            }
            if field_type.tp == sealdb_types::TYPE_YEAR {
                return Some((rest, Datum::Year(value)));
            }
            Some((rest, Datum::I64(value)))
        }
        0x04 => {
            let bytes: [u8; 8] = rest.get(..8)?.try_into().ok()?;
            rest = &rest[8..];
            let raw = u64::from_be_bytes(bytes);
            if matches!(
                field_type.tp,
                sealdb_types::TYPE_DATE
                    | sealdb_types::TYPE_DATETIME
                    | sealdb_types::TYPE_TIMESTAMP
                    | sealdb_types::TYPE_DURATION
            ) {
                let mut time = sealdb_types::Time::from_packed_u64(raw);
                time.tp = match field_type.tp {
                    sealdb_types::TYPE_DATE => sealdb_types::TimeType::Date,
                    sealdb_types::TYPE_DATETIME => sealdb_types::TimeType::Datetime,
                    sealdb_types::TYPE_TIMESTAMP => sealdb_types::TimeType::Timestamp,
                    _ => sealdb_types::TimeType::Time,
                };
                return Some((rest, Datum::Time(time)));
            }
            Some((rest, Datum::U64(raw)))
        }
        0x05 => {
            let bytes: [u8; 8] = rest.get(..8)?.try_into().ok()?;
            rest = &rest[8..];
            let flipped = u64::from_be_bytes(bytes);
            let bits = if flipped & 0x8000_0000_0000_0000 != 0 {
                flipped ^ 0x8000_0000_0000_0000
            } else {
                !flipped
            };
            Some((rest, Datum::F64(f64::from_bits(bits))))
        }
        0x06 => {
            let precision = *rest.first()? as usize;
            let scale = *rest.get(1)? as usize;
            rest = &rest[2..];
            let intg = precision.saturating_sub(scale);
            let words_int = intg / 9;
            let dig_int = intg - words_int * 9;
            let words_frac = scale / 9;
            let dig_frac = scale - words_frac * 9;
            const DIG2BYTES: [usize; 10] = [0, 1, 1, 2, 2, 3, 3, 4, 4, 4];
            let total = DIG2BYTES[dig_int] + words_int * 4 + words_frac * 4 + DIG2BYTES[dig_frac];
            let mut payload = rest.get(..total)?.to_vec();
            rest = &rest[total..];
            let negative = payload.first().is_some_and(|byte| byte & 0x80 == 0);
            if let Some(first) = payload.first_mut() {
                *first ^= 0x80;
            }
            if negative {
                for byte in &mut payload {
                    *byte ^= 0xff;
                }
            }
            let mut offset = 0usize;
            let mut int_text = String::new();
            let mut frac_text = String::new();
            let read_group = |payload: &[u8], offset: &mut usize, width: usize| -> u32 {
                let nbytes = DIG2BYTES[width];
                let mut value = 0u32;
                for byte in &payload[*offset..*offset + nbytes] {
                    value = (value << 8) | u32::from(*byte);
                }
                *offset += nbytes;
                value
            };
            if dig_int > 0 {
                let value = read_group(&payload, &mut offset, dig_int);
                int_text.push_str(&format!("{value:0dig_int$}"));
            }
            for _ in 0..words_int {
                let value = read_group(&payload, &mut offset, 9);
                int_text.push_str(&format!("{value:09}"));
            }
            for _ in 0..words_frac {
                let value = read_group(&payload, &mut offset, 9);
                frac_text.push_str(&format!("{value:09}"));
            }
            if dig_frac > 0 {
                let value = read_group(&payload, &mut offset, dig_frac);
                let width = dig_frac;
                frac_text.push_str(&format!("{value:0width$}"));
            }
            let int_text = int_text.trim_start_matches('0');
            let int_text = if int_text.is_empty() { "0" } else { int_text };
            let sign = if negative { "-" } else { "" };
            let numeric = if scale == 0 {
                format!("{sign}{int_text}")
            } else {
                format!("{sign}{int_text}.{frac_text}")
            };
            let decimal = sealdb_types::MyDecimal::parse(&numeric).ok()?;
            Some((rest, Datum::Decimal(decimal)))
        }
        _ => None,
    }
}

/// TiDB `codec.EncodeValue` byte length of one TopN value: an integer or float
/// is a flag byte plus its 8-byte encoding; a string is a flag byte, a length
/// byte and the collation sort key, padded to a multiple of 8 bytes.
fn datum_encoded_size(value: &str, eval: Option<sealdb_types::field_type::EvalType>) -> i64 {
    match eval {
        Some(sealdb_types::field_type::EvalType::String) => {
            let padded = (value.len() as i64 + 7) / 8 * 8;
            2 + padded
        }
        _ => 9,
    }
}

/// TiDB `EmptyHistogramSize` / `EmptyBucketSize` (`statistics/histogram.go`):
/// a Go `Histogram` is 112 bytes and a `Bucket` is 24 bytes.
const EMPTY_HISTOGRAM_SIZE: i64 = 112;
const EMPTY_BUCKET_SIZE: i64 = 24;

fn column_histogram_memory(
    histogram: Option<&sealdb_statistics::table::Histogram>,
    eval: Option<sealdb_types::field_type::EvalType>,
) -> i64 {
    let Some(histogram) = histogram else {
        return 0;
    };
    // TiDB `Histogram.MemoryUsage` reports 0 for an empty histogram.
    if histogram.buckets.is_empty() {
        return 0;
    }
    // SealDB stores each bucket's two bounds inline as text; charge the same
    // fixed histogram/bucket headers plus the encoded bound payload (TiDB's
    // `Bounds` chunk is a single column of the bound datums).
    EMPTY_HISTOGRAM_SIZE
        + histogram.buckets.capacity() as i64 * EMPTY_BUCKET_SIZE
        + histogram
            .buckets
            .iter()
            .map(|bucket| {
                datum_encoded_size(&bucket.lower, eval) + datum_encoded_size(&bucket.upper, eval)
            })
            .sum::<i64>()
}

fn index_histogram_memory(histogram: Option<&sealdb_statistics::table::IndexHistogram>) -> i64 {
    let Some(histogram) = histogram else {
        return 0;
    };
    if histogram.buckets.is_empty() {
        return 0;
    }
    EMPTY_HISTOGRAM_SIZE
        + histogram.buckets.capacity() as i64 * EMPTY_BUCKET_SIZE
        + histogram
            .buckets
            .iter()
            .map(|bucket| bucket.lower.len() as i64 + bucket.upper.len() as i64)
            .sum::<i64>()
}

/// TiDB `cardinality.AvgColSize(col, count, false)`. Index rows always report
/// 0 (`show_stats.go` passes 0 for indices).
fn stats_avg_col_size(
    info: &TableInfo,
    column_info: &ColumnInfo,
    column: &sealdb_statistics::ColumnStats,
    row_count: u64,
) -> f64 {
    if row_count == 0 {
        return 0.0;
    }
    let count = row_count as f64;
    // Handle columns are encoded as varints in the row value; TiDB uses the
    // fixed 8-byte approximation.
    if info.pk_is_handle
        && info
            .handle_column()
            .is_some_and(|handle| handle.name.o().eq_ignore_ascii_case(column_info.name.o()))
    {
        return 8.0;
    }
    let hist_not_null = column
        .histogram
        .as_ref()
        .map(|histogram| histogram.not_null_count())
        .unwrap_or(0.0);
    let mut hist_count = hist_not_null + column.null_count as f64;
    if column.stats_ver >= 2 {
        hist_count += column
            .topn
            .as_ref()
            .map(|topn| {
                topn.items
                    .iter()
                    .map(|(_, count)| *count as f64)
                    .sum::<f64>()
            })
            .unwrap_or(0.0);
    }
    let not_null_ratio = if hist_count > 0.0 {
        (1.0 - column.null_count as f64 / hist_count).max(0.0)
    } else {
        1.0
    };
    if matches!(
        column_info.field_type.tp,
        TYPE_FLOAT | TYPE_DOUBLE | TYPE_DURATION | TYPE_DATE | TYPE_DATETIME | TYPE_TIMESTAMP
    ) {
        // `isKey=false`: float and temporal types always report their fixed
        // 8-byte width scaled by the non-null ratio; integer-like types fall
        // through to `tot_col_size / count`.
        return 8.0 * not_null_ratio;
    }
    let average = column.tot_col_size as f64 / count;
    (average * 100.0).round().max(0.0) / 100.0
}

#[allow(clippy::too_many_arguments)]
fn stats_histogram_row(
    db: &str,
    table: &str,
    partition: &str,
    name: &str,
    is_index: i64,
    updated_at: i64,
    distinct: u64,
    null_count: u64,
    avg_col_size: f64,
    correlation: f64,
    hist_mem: i64,
    topn_mem: i64,
    cms_mem: i64,
) -> Vec<Datum> {
    let update_time = if updated_at > 0 {
        Datum::Time(sealdb_types::Time::from_unix_secs(
            updated_at,
            sealdb_types::TimeType::Datetime,
        ))
    } else {
        Datum::Null
    };
    vec![
        Datum::Bytes(db.as_bytes().to_vec()),
        Datum::Bytes(table.as_bytes().to_vec()),
        Datum::Bytes(partition.as_bytes().to_vec()),
        Datum::Bytes(name.as_bytes().to_vec()),
        Datum::I64(is_index),
        update_time,
        Datum::I64(distinct as i64),
        Datum::I64(null_count as i64),
        Datum::F64(avg_col_size),
        Datum::F64(correlation),
        Datum::Bytes(b"allLoaded".to_vec()),
        Datum::I64(hist_mem + topn_mem + cms_mem),
        Datum::I64(hist_mem),
        Datum::I64(topn_mem),
        Datum::I64(cms_mem),
    ]
}

fn datum_text(value: &Datum) -> String {
    match value {
        Datum::Bytes(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        Datum::I64(number) => number.to_string(),
        Datum::U64(number) => number.to_string(),
        _ => String::new(),
    }
}

/// TiDB qualifies a bare sequence name in a `nextval(seq)` default with the
/// table's schema in `SHOW CREATE TABLE` (`nextval(`db`.`seq`)`).
fn qualify_sequence_default(default: &str, schema: &str) -> String {
    if schema.is_empty() {
        return default.to_string();
    }
    let lower = default.to_ascii_lowercase();
    let Some(pos) = lower.find("nextval") else {
        return default.to_string();
    };
    let after_name = pos + "nextval".len();
    let rest = &default[after_name..];
    let trimmed = rest.trim_start();
    if !trimmed.starts_with('(') {
        return default.to_string();
    }
    let Some(close_rel) = trimmed.find(')') else {
        return default.to_string();
    };
    let inner = trimmed[1..close_rel].trim();
    if inner.is_empty() || inner.contains('.') {
        return default.to_string();
    }
    let name = inner.trim_matches(|c| c == '`' || c == '"');
    let mut out = String::with_capacity(default.len() + schema.len() + 4);
    out.push_str(&default[..pos]);
    out.push_str("nextval(");
    out.push_str(&format!("`{schema}`.`{name}`"));
    out.push(')');
    out.push_str(&trimmed[close_rel + 1..]);
    out
}

const BUILTIN_FUNCTIONS: &[&str] = &[
    "abs",
    "acos",
    "adddate",
    "addtime",
    "aes_decrypt",
    "aes_encrypt",
    "and",
    "any_value",
    "ascii",
    "asin",
    "atan",
    "atan2",
    "benchmark",
    "bin",
    "bin_to_uuid",
    "bit_count",
    "bit_length",
    "bitand",
    "bitneg",
    "bitor",
    "bitxor",
    "case",
    "ceil",
    "ceiling",
    "char_func",
    "char_length",
    "character_length",
    "charset",
    "coalesce",
    "coercibility",
    "collation",
    "compress",
    "concat",
    "concat_ws",
    "connection_id",
    "conv",
    "convert",
    "convert_tz",
    "cos",
    "cot",
    "crc32",
    "curdate",
    "current_date",
    "current_resource_group",
    "current_role",
    "current_time",
    "current_timestamp",
    "current_user",
    "curtime",
    "database",
    "date",
    "date_add",
    "date_format",
    "date_sub",
    "datediff",
    "day",
    "dayname",
    "dayofmonth",
    "dayofweek",
    "dayofyear",
    "decode",
    "default_func",
    "degrees",
    "des_decrypt",
    "des_encrypt",
    "div",
    "elt",
    "encode",
    "encrypt",
    "eq",
    "exp",
    "export_set",
    "extract",
    "field",
    "find_in_set",
    "floor",
    "format",
    "format_bytes",
    "format_nano_time",
    "found_rows",
    "from_base64",
    "from_days",
    "from_unixtime",
    "ge",
    "get_format",
    "get_lock",
    "getparam",
    "greatest",
    "grouping",
    "gt",
    "hex",
    "hour",
    "if",
    "ifnull",
    "ilike",
    "in",
    "inet6_aton",
    "inet6_ntoa",
    "inet_aton",
    "inet_ntoa",
    "insert_func",
    "instr",
    "intdiv",
    "interval",
    "is_free_lock",
    "is_ipv4",
    "is_ipv4_compat",
    "is_ipv4_mapped",
    "is_ipv6",
    "is_used_lock",
    "is_uuid",
    "isfalse",
    "isnull",
    "istrue",
    "json_array",
    "json_array_append",
    "json_array_insert",
    "json_contains",
    "json_contains_path",
    "json_depth",
    "json_extract",
    "json_insert",
    "json_keys",
    "json_length",
    "json_memberof",
    "json_merge",
    "json_merge_patch",
    "json_merge_preserve",
    "json_object",
    "json_overlaps",
    "json_pretty",
    "json_quote",
    "json_remove",
    "json_replace",
    "json_schema_valid",
    "json_search",
    "json_set",
    "json_storage_free",
    "json_storage_size",
    "json_type",
    "json_unquote",
    "json_valid",
    "last_day",
    "last_insert_id",
    "lastval",
    "lcase",
    "le",
    "least",
    "left",
    "leftshift",
    "length",
    "like",
    "ln",
    "load_file",
    "localtime",
    "localtimestamp",
    "locate",
    "log",
    "log10",
    "log2",
    "lower",
    "lpad",
    "lt",
    "ltrim",
    "make_set",
    "makedate",
    "maketime",
    "master_pos_wait",
    "md5",
    "microsecond",
    "mid",
    "minus",
    "minute",
    "mod",
    "month",
    "monthname",
    "mul",
    "name_const",
    "ne",
    "nextval",
    "not",
    "now",
    "nulleq",
    "oct",
    "octet_length",
    "old_password",
    "or",
    "ord",
    "password_func",
    "period_add",
    "period_diff",
    "pi",
    "plus",
    "position",
    "pow",
    "power",
    "quarter",
    "quote",
    "radians",
    "rand",
    "random_bytes",
    "regexp",
    "regexp_instr",
    "regexp_like",
    "regexp_replace",
    "regexp_substr",
    "release_all_locks",
    "release_lock",
    "repeat",
    "replace",
    "reverse",
    "right",
    "rightshift",
    "round",
    "row_count",
    "rpad",
    "rtrim",
    "schema",
    "sec_to_time",
    "second",
    "session_user",
    "setval",
    "setvar",
    "sha",
    "sha1",
    "sha2",
    "sign",
    "sin",
    "sleep",
    "sm3",
    "space",
    "sqrt",
    "str_to_date",
    "strcmp",
    "subdate",
    "substr",
    "substring",
    "substring_index",
    "subtime",
    "sysdate",
    "system_user",
    "tan",
    "tidb_bounded_staleness",
    "tidb_current_tso",
    "tidb_decode_binary_plan",
    "tidb_decode_key",
    "tidb_decode_plan",
    "tidb_decode_sql_digests",
    "tidb_encode_index_key",
    "tidb_encode_record_key",
    "tidb_encode_sql_digest",
    "tidb_is_ddl_owner",
    "tidb_mvcc_info",
    "tidb_parse_tso",
    "tidb_parse_tso_logical",
    "tidb_row_checksum",
    "tidb_shard",
    "tidb_version",
    "time",
    "time_format",
    "time_to_sec",
    "timediff",
    "timestamp",
    "timestampadd",
    "timestampdiff",
    "to_base64",
    "to_days",
    "to_seconds",
    "translate",
    "trim",
    "truncate",
    "ucase",
    "unaryminus",
    "uncompress",
    "uncompressed_length",
    "unhex",
    "unix_timestamp",
    "upper",
    "user",
    "utc_date",
    "utc_time",
    "utc_timestamp",
    "uuid",
    "uuid_short",
    "uuid_to_bin",
    "validate_password_strength",
    "vec_as_text",
    "vec_cosine_distance",
    "vec_dims",
    "vec_from_text",
    "vec_l1_distance",
    "vec_l2_distance",
    "vec_l2_norm",
    "vec_negative_inner_product",
    "version",
    "vitess_hash",
    "week",
    "weekday",
    "weekofyear",
    "weight_string",
    "xor",
    "year",
    "yearweek",
];

fn show_like_ok(name: &str, pattern: Option<&str>) -> bool {
    match pattern {
        None => true,
        Some(pat) => show_like_match(name.as_bytes(), pat.as_bytes()),
    }
}

/// MySQL LIKE (`%` / `_`), case-insensitive for identifier SHOW filters.
/// Shared with `SHOW VARIABLES LIKE` (evaluated by the session layer).
pub fn show_like_match(text: &[u8], pattern: &[u8]) -> bool {
    show_like_at(text, 0, pattern, 0)
}

fn show_like_at(text: &[u8], ti: usize, pattern: &[u8], pi: usize) -> bool {
    if pi == pattern.len() {
        return ti == text.len();
    }
    match pattern[pi] {
        b'%' => {
            show_like_at(text, ti, pattern, pi + 1)
                || (ti < text.len() && show_like_at(text, ti + 1, pattern, pi))
        }
        b'_' => ti < text.len() && show_like_at(text, ti + 1, pattern, pi + 1),
        // MySQL pattern escapes: `\%`, `\_` and `\\` stand for the character
        // itself (the string-literal layer keeps them intact for LIKE).
        b'\\' if pi + 1 < pattern.len() => {
            let ch = pattern[pi + 1];
            ti < text.len()
                && text[ti].eq_ignore_ascii_case(&ch)
                && show_like_at(text, ti + 1, pattern, pi + 2)
        }
        ch => {
            ti < text.len()
                && text[ti].eq_ignore_ascii_case(&ch)
                && show_like_at(text, ti + 1, pattern, pi + 1)
        }
    }
}

/// TiDB prints an expression-index key part with lowercase SQL keywords
/// (`cast(`c2` as signed array)`), while SealDB's parser restore emits the
/// CAST target in uppercase. Only bare words change: quoted literals and
/// backticked identifiers are copied verbatim.
fn lower_index_expr_keywords(expr: &str) -> String {
    const KEYWORDS: [&str; 7] = [
        "cast", "as", "signed", "unsigned", "array", "binary", "char",
    ];
    let bytes = expr.as_bytes();
    let mut out = String::with_capacity(expr.len());
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            let ch = expr[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            if b == b'\\' && q != b'`' {
                if let Some(escaped) = expr[i..].chars().next() {
                    out.push(escaped);
                    i += escaped.len_utf8();
                }
            } else if b == q {
                quote = None;
            }
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if b.is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &expr[start..i];
            if KEYWORDS.iter().any(|k| word.eq_ignore_ascii_case(k)) {
                out.push_str(&word.to_ascii_lowercase());
            } else {
                out.push_str(word);
            }
            continue;
        }
        let ch = expr[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

const SHOW_PRIVILEGES: &[(&str, &str, &str)] = &[
    ("Alter", "Tables", "To alter the table"),
    (
        "Alter routine",
        "Functions,Procedures",
        "To alter or drop stored functions/procedures",
    ),
    (
        "Config",
        "Server Admin",
        "To use SHOW CONFIG and SET CONFIG statements",
    ),
    (
        "Create",
        "Databases,Tables,Indexes",
        "To create new databases and tables",
    ),
    (
        "Create routine",
        "Databases",
        "To use CREATE FUNCTION/PROCEDURE",
    ),
    ("Create role", "Server Admin", "To create new roles"),
    (
        "Create temporary tables",
        "Databases",
        "To use CREATE TEMPORARY TABLE",
    ),
    ("Create view", "Tables", "To create new views"),
    ("Create user", "Server Admin", "To create new users"),
    ("Delete", "Tables", "To delete existing rows"),
    (
        "Drop",
        "Databases,Tables",
        "To drop databases, tables, and views",
    ),
    ("Drop role", "Server Admin", "To drop roles"),
    (
        "Event",
        "Server Admin",
        "To create, alter, drop and execute events",
    ),
    (
        "Execute",
        "Functions,Procedures",
        "To execute stored routines",
    ),
    (
        "File",
        "File access on server",
        "To read and write files on the server",
    ),
    (
        "Grant option",
        "Databases,Tables,Functions,Procedures",
        "To give to other users those privileges you possess",
    ),
    ("Index", "Tables", "To create or drop indexes"),
    ("Insert", "Tables", "To insert data into tables"),
    (
        "Lock tables",
        "Databases",
        "To use LOCK TABLES (together with SELECT privilege)",
    ),
    (
        "Process",
        "Server Admin",
        "To view the plain text of currently executing queries",
    ),
    ("Proxy", "Server Admin", "To make proxy user possible"),
    (
        "References",
        "Databases,Tables",
        "To have references on tables",
    ),
    (
        "Reload",
        "Server Admin",
        "To reload or refresh tables, logs and privileges",
    ),
    (
        "Replication client",
        "Server Admin",
        "To ask where the slave or master servers are",
    ),
    (
        "Replication slave",
        "Server Admin",
        "To read binary log events from the master",
    ),
    ("Select", "Tables", "To retrieve rows from table"),
    (
        "Show databases",
        "Server Admin",
        "To see all databases with SHOW DATABASES",
    ),
    ("Show view", "Tables", "To see views with SHOW CREATE VIEW"),
    ("Shutdown", "Server Admin", "To shut down the server"),
    (
        "Super",
        "Server Admin",
        "To use KILL thread, SET GLOBAL, CHANGE MASTER, etc.",
    ),
    ("Trigger", "Tables", "To use triggers"),
    (
        "Create tablespace",
        "Server Admin",
        "To create/alter/drop tablespaces",
    ),
    ("Update", "Tables", "To update existing rows"),
    (
        "Usage",
        "Server Admin",
        "No privileges - allow connect only",
    ),
    ("BACKUP_ADMIN", "Server Admin", ""),
    ("RESTORE_ADMIN", "Server Admin", ""),
    ("SYSTEM_USER", "Server Admin", ""),
    ("SYSTEM_VARIABLES_ADMIN", "Server Admin", ""),
    ("ROLE_ADMIN", "Server Admin", ""),
    ("CONNECTION_ADMIN", "Server Admin", ""),
    ("PLACEMENT_ADMIN", "Server Admin", ""),
    ("DASHBOARD_CLIENT", "Server Admin", ""),
    ("RESTRICTED_TABLES_ADMIN", "Server Admin", ""),
    ("RESTRICTED_STATUS_ADMIN", "Server Admin", ""),
    ("RESTRICTED_VARIABLES_ADMIN", "Server Admin", ""),
    ("RESTRICTED_USER_ADMIN", "Server Admin", ""),
    ("RESTRICTED_CONNECTION_ADMIN", "Server Admin", ""),
    ("RESTRICTED_REPLICA_WRITER_ADMIN", "Server Admin", ""),
    ("RESOURCE_GROUP_ADMIN", "Server Admin", ""),
    ("RESOURCE_GROUP_USER", "Server Admin", ""),
];
