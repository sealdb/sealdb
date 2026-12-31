use super::ddl::TableName;
use super::expressions::ExprNode;
use crate::format::RestoreCtx;
use sealdb_errno::Result;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PrivilegeType(u64);

impl PrivilegeType {
    pub const SELECT: Self = Self(1 << 0);
    pub const INSERT: Self = Self(1 << 1);
    pub const UPDATE: Self = Self(1 << 2);
    pub const DELETE: Self = Self(1 << 3);
    pub const CREATE: Self = Self(1 << 4);
    pub const DROP: Self = Self(1 << 5);
    /// `SHOW VIEW`: required by `EXPLAIN`/`SHOW` on a VIEW (TiDB
    /// `mysql.ShowViewPriv`, `ErrViewNoExplain` when missing).
    pub const SHOW_VIEW: Self = Self(1 << 6);
    /// `CREATE VIEW`: required to create or replace a VIEW (TiDB
    /// `mysql.CreateViewPriv`).
    pub const CREATE_VIEW: Self = Self(1 << 7);
    pub const RELOAD: Self = Self(1 << 8);
    pub const SHUTDOWN: Self = Self(1 << 9);
    pub const PROCESS: Self = Self(1 << 10);
    pub const FILE: Self = Self(1 << 11);
    pub const REFERENCES: Self = Self(1 << 12);
    pub const INDEX: Self = Self(1 << 13);
    pub const ALTER: Self = Self(1 << 14);
    pub const SUPER: Self = Self(1 << 15);
    pub const CREATE_TEMP_TABLES: Self = Self(1 << 16);
    pub const LOCK_TABLES: Self = Self(1 << 17);
    pub const EXECUTE: Self = Self(1 << 18);
    pub const CREATE_ROUTINE: Self = Self(1 << 19);
    pub const ALTER_ROUTINE: Self = Self(1 << 20);
    pub const CREATE_USER: Self = Self(1 << 21);
    pub const EVENT: Self = Self(1 << 22);
    pub const TRIGGER: Self = Self(1 << 23);
    pub const CREATE_TABLESPACE: Self = Self(1 << 24);
    pub const CREATE_ROLE: Self = Self(1 << 25);
    pub const DROP_ROLE: Self = Self(1 << 26);
    pub const REPLICATION_SLAVE: Self = Self(1 << 27);
    pub const REPLICATION_CLIENT: Self = Self(1 << 28);
    pub const SYSTEM_USER: Self = Self(1 << 29);
    pub const CONFIG: Self = Self(1 << 30);

    /// Every static privilege in MySQL/TiDB (`GRANT ALL`).
    pub const ALL: Self = Self((1 << 31) - 1);

    /// Display order (TiDB `mysql.PrivilegeType.String()` bit order):
    /// SELECT, INSERT, UPDATE, DELETE, CREATE, DROP, PROCESS, REFERENCES,
    /// INDEX, ALTER, SUPER, CREATE TEMPORARY TABLES, LOCK TABLES, EXECUTE,
    /// CREATE ROUTINE, ALTER ROUTINE, CREATE USER, EVENT, TRIGGER,
    /// CREATE TABLESPACE, CREATE ROLE, DROP ROLE, REPLICATION SLAVE,
    /// REPLICATION CLIENT, CREATE VIEW, SHOW VIEW, RELOAD, SHUTDOWN, FILE,
    /// CONFIG, SYSTEM_USER.
    pub const DISPLAY_ORDER: [(&'static str, Self); 31] = [
        ("SELECT", Self::SELECT),
        ("INSERT", Self::INSERT),
        ("UPDATE", Self::UPDATE),
        ("DELETE", Self::DELETE),
        ("CREATE", Self::CREATE),
        ("DROP", Self::DROP),
        ("PROCESS", Self::PROCESS),
        ("REFERENCES", Self::REFERENCES),
        ("INDEX", Self::INDEX),
        ("ALTER", Self::ALTER),
        ("SUPER", Self::SUPER),
        ("CREATE TEMPORARY TABLES", Self::CREATE_TEMP_TABLES),
        ("LOCK TABLES", Self::LOCK_TABLES),
        ("EXECUTE", Self::EXECUTE),
        ("CREATE ROUTINE", Self::CREATE_ROUTINE),
        ("ALTER ROUTINE", Self::ALTER_ROUTINE),
        ("CREATE USER", Self::CREATE_USER),
        ("EVENT", Self::EVENT),
        ("TRIGGER", Self::TRIGGER),
        ("CREATE TABLESPACE", Self::CREATE_TABLESPACE),
        ("CREATE ROLE", Self::CREATE_ROLE),
        ("DROP ROLE", Self::DROP_ROLE),
        ("REPLICATION SLAVE", Self::REPLICATION_SLAVE),
        ("REPLICATION CLIENT", Self::REPLICATION_CLIENT),
        ("CREATE VIEW", Self::CREATE_VIEW),
        ("SHOW VIEW", Self::SHOW_VIEW),
        ("RELOAD", Self::RELOAD),
        ("SHUTDOWN", Self::SHUTDOWN),
        ("FILE", Self::FILE),
        ("CONFIG", Self::CONFIG),
        ("SYSTEM_USER", Self::SYSTEM_USER),
    ];

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// True when the masks share at least one privilege bit (TiDB
    /// `RequestVerification` accepts any bit of the requested mask:
    /// `priv & requested != 0`).
    pub fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    pub fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn is_all(self) -> bool {
        self == Self::ALL
    }

    /// Bitmask for persistence (mysql.user-style grant bits).
    pub fn bits(self) -> u64 {
        self.0
    }

    pub fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    pub fn names(self) -> Vec<&'static str> {
        if self.is_all() {
            return vec!["ALL"];
        }
        let mut names = Vec::new();
        for (name, bit) in Self::DISPLAY_ORDER {
            if self.contains(bit) {
                names.push(name);
            }
        }
        names
    }

    /// `mysql.tables_priv.table_priv` rendering: TiDB stores the privileges in
    /// the `SET` column declaration order and with title case
    /// (`Select,Show View`).
    pub fn table_priv_set_names(self) -> Vec<&'static str> {
        let mut names = Vec::new();
        for (bit, name) in [
            (Self::SELECT, "Select"),
            (Self::INSERT, "Insert"),
            (Self::UPDATE, "Update"),
            (Self::DELETE, "Delete"),
            (Self::CREATE, "Create"),
            (Self::DROP, "Drop"),
            (Self::REFERENCES, "References"),
            (Self::INDEX, "Index"),
            (Self::ALTER, "Alter"),
            (Self::CREATE_VIEW, "Create View"),
            (Self::SHOW_VIEW, "Show View"),
            (Self::TRIGGER, "Trigger"),
        ] {
            if self.contains(bit) {
                names.push(name);
            }
        }
        names
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GrantLevelType {
    Global,
    DB,
    Table,
}

#[derive(Clone, Debug)]
pub struct GrantLevel {
    pub level: GrantLevelType,
    pub db_name: String,
    pub table_name: String,
}

impl GrantLevel {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        match self.level {
            GrantLevelType::Global => ctx.write_str("*.*"),
            GrantLevelType::DB => {
                if self.db_name.is_empty() {
                    ctx.write_str("*");
                } else {
                    ctx.write_name(&self.db_name);
                    ctx.write_str(".*");
                }
            }
            GrantLevelType::Table => {
                if !self.db_name.is_empty() {
                    ctx.write_name(&self.db_name);
                    ctx.write_str(".");
                }
                ctx.write_name(&self.table_name);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserIdentity {
    pub username: String,
    pub hostname: String,
}

impl UserIdentity {
    pub fn new(username: impl Into<String>, hostname: impl Into<String>) -> Self {
        Self {
            username: username.into(),
            hostname: hostname.into(),
        }
    }

    pub fn root() -> Self {
        Self::new("root", "%")
    }

    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&format!("'{}'@'{}'", self.username, self.hostname));
        Ok(())
    }

    pub fn display(&self) -> String {
        format!("{}@{}", self.username, self.hostname)
    }
}

#[derive(Clone, Debug)]
pub struct PrivElem {
    pub tp: PrivilegeType,
    /// Column list for `GRANT SELECT (c1, c2) ON t` (empty = table-level).
    pub cols: Vec<String>,
}

impl PrivElem {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.tp.names().join(", "));
        if !self.cols.is_empty() {
            ctx.write_str(" (");
            for (i, col) in self.cols.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(", ");
                }
                ctx.write_name(col);
            }
            ctx.write_str(")");
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct GrantStmt {
    pub privs: Vec<PrivElem>,
    pub level: GrantLevel,
    pub users: Vec<UserIdentity>,
    /// TiDB/MySQL `WITH GRANT OPTION`.
    pub with_grant: bool,
    /// TiDB dynamic privileges (`BACKUP_ADMIN`, `ROLE_ADMIN`, …) on `*.*`.
    pub dynamic_privs: Vec<String>,
    /// `GRANT … IDENTIFIED BY 'pwd'`: when the account does not exist and
    /// `NO_AUTO_CREATE_USER` is off, MySQL creates it with this password.
    pub auth: Option<String>,
    /// `GRANT … REQUIRE {SSL|X509|ISSUER|SUBJECT|CIPHER|NONE}`.
    pub require: Option<RequireClause>,
}

impl GrantStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("GRANT ");
        if !self.dynamic_privs.is_empty() {
            for (i, name) in self.dynamic_privs.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(", ");
                }
                ctx.write_str(name);
            }
        } else {
            restore_privs(&self.privs, ctx)?;
        }
        ctx.write_str(" ON ");
        self.level.restore(ctx)?;
        ctx.write_str(" TO ");
        restore_users(&self.users, ctx)?;
        if self.with_grant {
            ctx.write_str(" WITH GRANT OPTION");
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct RevokeStmt {
    pub privs: Vec<PrivElem>,
    pub level: GrantLevel,
    pub users: Vec<UserIdentity>,
    /// `REVOKE GRANT OPTION FOR ...` clears only the grant option bit.
    pub grant_option: bool,
    /// TiDB dynamic privileges to revoke.
    pub dynamic_privs: Vec<String>,
}

impl RevokeStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("REVOKE ");
        if self.grant_option {
            ctx.write_str("GRANT OPTION FOR ");
        }
        if !self.dynamic_privs.is_empty() {
            for (i, name) in self.dynamic_privs.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(", ");
                }
                ctx.write_str(name);
            }
        } else {
            restore_privs(&self.privs, ctx)?;
        }
        ctx.write_str(" ON ");
        self.level.restore(ctx)?;
        ctx.write_str(" FROM ");
        restore_users(&self.users, ctx)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequireClause {
    /// `REQUIRE NONE`: clears every SSL requirement.
    pub none: bool,
    /// `REQUIRE SSL` (`mysql.user.ssl_type = 'ANY'`).
    pub ssl: bool,
    /// `REQUIRE X509` (`mysql.user.ssl_type = 'X509'`).
    pub x509: bool,
    pub issuer: Option<String>,
    pub subject: Option<String>,
    pub cipher: Option<String>,
}

impl RequireClause {
    pub fn is_empty(&self) -> bool {
        !self.none
            && !self.ssl
            && !self.x509
            && self.issuer.is_none()
            && self.subject.is_none()
            && self.cipher.is_none()
    }

    /// `mysql.user.ssl_type` / `mysql.global_priv` numeric `ssl_type`.
    pub fn ssl_type(&self) -> i64 {
        if self.ssl {
            1
        } else if self.x509 {
            2
        } else if self.issuer.is_some() || self.subject.is_some() || self.cipher.is_some() {
            3
        } else {
            0
        }
    }

    /// TiDB `mysql.global_priv.Priv` JSON fragment for the SSL fields.
    pub fn priv_json(&self) -> String {
        let mut parts = Vec::new();
        let ssl_type = self.ssl_type();
        if ssl_type != 0 {
            parts.push(format!("\"ssl_type\":{ssl_type}"));
        }
        if let Some(cipher) = &self.cipher {
            parts.push(format!("\"ssl_cipher\":{}", json_quote(cipher)));
        }
        if let Some(issuer) = &self.issuer {
            parts.push(format!("\"x509_issuer\":{}", json_quote(issuer)));
        }
        if let Some(subject) = &self.subject {
            parts.push(format!("\"x509_subject\":{}", json_quote(subject)));
        }
        format!("{{{}}}", parts.join(","))
    }

    /// `SHOW CREATE USER …` suffix: `REQUIRE CIPHER '…' ISSUER '…' SUBJECT '…'`.
    pub fn restore(&self) -> String {
        if self.ssl {
            return "REQUIRE SSL".to_string();
        }
        if self.x509 {
            return "REQUIRE X509".to_string();
        }
        let mut out = String::from("REQUIRE");
        if let Some(cipher) = &self.cipher {
            out.push_str(&format!(" CIPHER '{}'", escape_single_quote(cipher)));
        }
        if let Some(issuer) = &self.issuer {
            out.push_str(&format!(" ISSUER '{}'", escape_single_quote(issuer)));
        }
        if let Some(subject) = &self.subject {
            out.push_str(&format!(" SUBJECT '{}'", escape_single_quote(subject)));
        }
        if out == "REQUIRE" {
            out.push_str(" NONE");
        }
        out
    }
}

fn escape_single_quote(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\'', "\\'")
}

fn json_quote(value: &str) -> String {
    let mut out = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `CREATE USER 'u'@'%' [IDENTIFIED BY 'pwd']` (TiDB `CreateUserStmt`).
#[derive(Clone, Debug)]
pub struct CreateUserStmt {
    pub if_not_exists: bool,
    pub users: Vec<UserSpec>,
}

impl CreateUserStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("CREATE USER ");
        if self.if_not_exists {
            ctx.write_str("IF NOT EXISTS ");
        }
        for (i, spec) in self.users.iter().enumerate() {
            if i > 0 {
                ctx.write_str(", ");
            }
            spec.restore(ctx)?;
        }
        Ok(())
    }
}

/// `DROP USER [IF EXISTS] 'u'@'%'`.
#[derive(Clone, Debug)]
pub struct DropUserStmt {
    pub if_exists: bool,
    pub users: Vec<UserIdentity>,
}

impl DropUserStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("DROP USER ");
        if self.if_exists {
            ctx.write_str("IF EXISTS ");
        }
        restore_users(&self.users, ctx)
    }
}

/// `PASSWORD EXPIRE …` option of `CREATE USER` / `ALTER USER`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PasswordExpireOption {
    /// Bare `PASSWORD EXPIRE`: mark the password expired, keep the lifetime.
    Expire,
    /// `PASSWORD EXPIRE DEFAULT`: lifetime returns to the global default (NULL).
    Default,
    /// `PASSWORD EXPIRE NEVER`: lifetime 0.
    Never,
    /// `PASSWORD EXPIRE INTERVAL n DAY`: lifetime `n` days.
    Interval(u64),
}

#[derive(Clone, Debug)]
pub struct UserSpec {
    pub user: UserIdentity,
    /// `IDENTIFIED BY 'pwd'` password (plain text, encoded at execution).
    pub auth: Option<String>,
    /// `IDENTIFIED WITH 'plugin'`.
    pub auth_plugin: Option<String>,
    /// `IDENTIFIED WITH 'plugin' AS 'hash'` (the string is already encoded).
    pub auth_is_hash: bool,
    /// `RESOURCE GROUP name` user attribute.
    pub resource_group: Option<String>,
    /// `COMMENT '…'` user attribute.
    pub comment: Option<String>,
    /// `ATTRIBUTE '<json>'` user attribute object.
    pub attribute: Option<String>,
    /// `REQUIRE …` SSL/TLS requirement.
    pub require: Option<RequireClause>,
    /// `PASSWORD EXPIRE …` (the last occurrence wins).
    pub password_expire: Option<PasswordExpireOption>,
    /// `PASSWORD HISTORY {DEFAULT | n}`; `None` when the clause is absent.
    pub password_history: Option<Option<u64>>,
    /// `PASSWORD REUSE INTERVAL {DEFAULT | n DAY}`; `None` when absent.
    pub password_reuse: Option<Option<u64>>,
}

impl UserSpec {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        self.user.restore(ctx)?;
        if let Some(plugin) = &self.auth_plugin {
            ctx.write_str(" IDENTIFIED WITH ");
            ctx.write_str(&format!("'{plugin}'"));
            if let Some(auth) = &self.auth {
                ctx.write_str(if self.auth_is_hash { " AS " } else { " BY " });
                ctx.write_str(&format!("'{auth}'"));
            }
        } else if let Some(auth) = &self.auth {
            ctx.write_str(" IDENTIFIED BY ");
            ctx.write_str(&format!("'{auth}'"));
        }
        if let Some(require) = &self.require {
            ctx.write_str(" ");
            ctx.write_str(&require.restore());
        }
        if let Some(group) = &self.resource_group {
            ctx.write_str(" RESOURCE GROUP ");
            ctx.write_str(group);
        }
        if let Some(comment) = &self.comment {
            ctx.write_str(" COMMENT ");
            ctx.write_str(&format!("'{comment}'"));
        }
        if let Some(attribute) = &self.attribute {
            ctx.write_str(" ATTRIBUTE ");
            ctx.write_str(&format!("'{attribute}'"));
        }
        match &self.password_expire {
            Some(PasswordExpireOption::Expire) => ctx.write_str(" PASSWORD EXPIRE"),
            Some(PasswordExpireOption::Default) => ctx.write_str(" PASSWORD EXPIRE DEFAULT"),
            Some(PasswordExpireOption::Never) => ctx.write_str(" PASSWORD EXPIRE NEVER"),
            Some(PasswordExpireOption::Interval(days)) => {
                ctx.write_str(&format!(" PASSWORD EXPIRE INTERVAL {days} DAY"))
            }
            None => {}
        }
        if let Some(history) = self.password_history {
            match history {
                Some(days) => ctx.write_str(&format!(" PASSWORD HISTORY {days}")),
                None => ctx.write_str(" PASSWORD HISTORY DEFAULT"),
            }
        }
        if let Some(reuse) = self.password_reuse {
            match reuse {
                Some(days) => ctx.write_str(&format!(" PASSWORD REUSE INTERVAL {days} DAY")),
                None => ctx.write_str(" PASSWORD REUSE INTERVAL DEFAULT"),
            }
        }
        Ok(())
    }

    pub fn new(user: UserIdentity, auth: Option<String>) -> Self {
        Self {
            user,
            auth,
            auth_plugin: None,
            auth_is_hash: false,
            resource_group: None,
            comment: None,
            attribute: None,
            require: None,
            password_expire: None,
            password_history: None,
            password_reuse: None,
        }
    }
}

/// `ALTER USER 'u'@'%' IDENTIFIED BY 'pwd' | COMMENT '…' | RESOURCE GROUP g`.
#[derive(Clone, Debug)]
pub struct AlterUserStmt {
    pub if_exists: bool,
    pub users: Vec<UserSpec>,
}

impl AlterUserStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("ALTER USER ");
        if self.if_exists {
            ctx.write_str("IF EXISTS ");
        }
        for (i, spec) in self.users.iter().enumerate() {
            if i > 0 {
                ctx.write_str(", ");
            }
            spec.restore(ctx)?;
        }
        Ok(())
    }
}

/// `CREATE ROLE r1 [, r2 ...]` (TiDB `CreateRoleStmt`).
#[derive(Clone, Debug)]
pub struct CreateRoleStmt {
    pub if_not_exists: bool,
    pub roles: Vec<UserIdentity>,
}

impl CreateRoleStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("CREATE ROLE ");
        if self.if_not_exists {
            ctx.write_str("IF NOT EXISTS ");
        }
        restore_role_names(&self.roles, ctx)
    }
}

/// `DROP ROLE r1 [, r2 ...]`.
#[derive(Clone, Debug)]
pub struct DropRoleStmt {
    pub if_exists: bool,
    pub roles: Vec<UserIdentity>,
}

impl DropRoleStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("DROP ROLE ");
        if self.if_exists {
            ctx.write_str("IF EXISTS ");
        }
        restore_role_names(&self.roles, ctx)
    }
}

/// `GRANT r1 [, r2 ...] TO user` (no ON clause).
#[derive(Clone, Debug)]
pub struct GrantRoleStmt {
    pub roles: Vec<UserIdentity>,
    pub users: Vec<UserIdentity>,
}

impl GrantRoleStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("GRANT ");
        restore_role_names(&self.roles, ctx)?;
        ctx.write_str(" TO ");
        restore_users(&self.users, ctx)
    }
}

/// `REVOKE r1 [, r2 ...] FROM user`.
#[derive(Clone, Debug)]
pub struct RevokeRoleStmt {
    pub roles: Vec<UserIdentity>,
    pub users: Vec<UserIdentity>,
}

impl RevokeRoleStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("REVOKE ");
        restore_role_names(&self.roles, ctx)?;
        ctx.write_str(" FROM ");
        restore_users(&self.users, ctx)
    }
}

/// `SET ROLE` target (TiDB `SetRoleStmt`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SetRoleKind {
    None,
    All,
    Roles(Vec<UserIdentity>),
}

#[derive(Clone, Debug)]
pub struct SetRoleStmt {
    pub kind: SetRoleKind,
}

impl SetRoleStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("SET ROLE ");
        match &self.kind {
            SetRoleKind::None => ctx.write_str("NONE"),
            SetRoleKind::All => ctx.write_str("ALL"),
            SetRoleKind::Roles(roles) => restore_role_names(roles, ctx)?,
        }
        Ok(())
    }
}

/// `SET DEFAULT ROLE {NONE | ALL | role [, role] …} TO user [, user] …`
/// (TiDB `SetDefaultRoleStmt`).
#[derive(Clone, Debug)]
pub struct SetDefaultRoleStmt {
    pub kind: SetRoleKind,
    pub users: Vec<UserIdentity>,
}

impl SetDefaultRoleStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("SET DEFAULT ROLE ");
        match &self.kind {
            SetRoleKind::None => ctx.write_str("NONE"),
            SetRoleKind::All => ctx.write_str("ALL"),
            SetRoleKind::Roles(roles) => restore_role_names(roles, ctx)?,
        }
        ctx.write_str(" TO ");
        for (i, user) in self.users.iter().enumerate() {
            if i > 0 {
                ctx.write_str(", ");
            }
            user.restore(ctx)?;
        }
        Ok(())
    }
}

fn restore_role_names(roles: &[UserIdentity], ctx: &mut RestoreCtx) -> Result<()> {
    for (i, role) in roles.iter().enumerate() {
        if i > 0 {
            ctx.write_str(", ");
        }
        if role.hostname == "%" {
            ctx.write_name(&role.username);
        } else {
            role.restore(ctx)?;
        }
    }
    Ok(())
}

fn restore_privs(privs: &[PrivElem], ctx: &mut RestoreCtx) -> Result<()> {
    for (i, elem) in privs.iter().enumerate() {
        if i > 0 {
            ctx.write_str(", ");
        }
        elem.restore(ctx)?;
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct AnalyzeTableStmt {
    pub table: TableName,
    /// Extra tables for `ANALYZE TABLE t1, t2, t3` (TiDB multi-table).
    pub tables: Vec<TableName>,
    /// `ANALYZE TABLE t PARTITION p0, p1`: restrict the scan to these
    /// partitions (TiDB keeps per-partition statistics).
    pub partitions: Vec<String>,
    /// Optional index names for `ANALYZE TABLE t INDEX idx1, idx2`.
    pub indexes: Vec<String>,
    /// `ANALYZE TABLE t COLUMNS c1, c2`: only collect these columns. Empty
    /// means every eligible column (`ALL COLUMNS`).
    pub columns: Vec<String>,
    /// `WITH n BUCKETS`: histogram bucket count (TiDB default 256).
    pub bucket_count: Option<u64>,
    /// `WITH n TOPN`: most-frequent-value count kept per histogram (TiDB
    /// default 20).
    pub topn_count: Option<u64>,
}

impl AnalyzeTableStmt {
    pub fn all_tables(&self) -> Vec<&TableName> {
        if self.tables.is_empty() {
            vec![&self.table]
        } else {
            self.tables.iter().collect()
        }
    }

    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("ANALYZE TABLE ");
        if self.tables.is_empty() {
            self.table.restore(ctx)?;
        } else {
            for (i, t) in self.tables.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(", ");
                }
                t.restore(ctx)?;
            }
        }
        if !self.partitions.is_empty() {
            ctx.write_str(" PARTITION ");
            for (i, name) in self.partitions.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(", ");
                }
                ctx.write_name(name);
            }
        }
        if !self.indexes.is_empty() {
            ctx.write_str(" INDEX ");
            for (i, name) in self.indexes.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(", ");
                }
                ctx.write_name(name);
            }
        }
        if !self.columns.is_empty() {
            ctx.write_str(" COLUMNS ");
            for (i, name) in self.columns.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(", ");
                }
                ctx.write_name(name);
            }
        }
        if let Some(topn) = self.topn_count {
            ctx.write_str(&format!(" WITH {topn} TOPN"));
        }
        if let Some(buckets) = self.bucket_count {
            ctx.write_str(&format!(" WITH {buckets} BUCKETS"));
        }
        Ok(())
    }
}

fn restore_users(users: &[UserIdentity], ctx: &mut RestoreCtx) -> Result<()> {
    for (i, user) in users.iter().enumerate() {
        if i > 0 {
            ctx.write_str(", ");
        }
        user.restore(ctx)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShowStmtKind {
    Databases,
    Tables,
    Columns,
    Grants,
    CreateTable,
    CreateView,
    /// `SHOW CREATE SEQUENCE <name>`: permanent sequence DDL. Temporary
    /// tables never shadow the sequence namespace.
    CreateSequence,
    CreateDatabase,
    /// `SHOW CREATE USER 'u'@'%'`: the account's `CREATE USER` DDL.
    CreateUser,
    Index,
    Charset,
    Collation,
    /// `ADMIN SHOW DDL JOBS`
    DdlJobs,
    /// `SHOW BINDINGS`
    Bindings,
    /// `SHOW STATS_LOCKED`
    StatsLocked,
    /// `SHOW STATS_TOPN [WHERE …]`
    StatsTopN,
    /// `SHOW STATS_BUCKETS [WHERE …]`
    StatsBuckets,
    /// `SHOW STATS_HISTOGRAMS [WHERE …]`
    StatsHistograms,
    /// `SHOW WARNINGS`
    Warnings,
    /// `SHOW TABLE <tbl> NEXT_ROW_ID`: allocator high-water marks of the
    /// table's auto ids (row id / auto_increment / auto_random).
    NextRowId,
    /// `SHOW [GLOBAL|SESSION] VARIABLES [LIKE …|WHERE …]`
    Variables,
    /// `SHOW OPEN TABLES [FROM|IN db]`
    OpenTables,
    /// `SHOW ERRORS`
    Errors,
    /// `SHOW BUILTINS`
    Builtins,
    /// `SHOW TABLE STATUS [LIKE …]`
    TableStatus,
    /// `SHOW ENGINES`
    Engines,
    /// `SHOW MASTER STATUS`
    MasterStatus,
    /// `SHOW PRIVILEGES`
    Privileges,
}

/// `SHOW … VARIABLES` scope; TiDB's `SHOW VARIABLES` defaults to the session.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ShowVarScope {
    #[default]
    Session,
    Global,
}

/// `SHOW … LIKE 'pat'` / `SHOW … WHERE <cond>` filter.
#[derive(Clone, Debug)]
pub enum ShowVarFilter {
    Like(String),
    /// Boxed: `ExprNode` is far larger than the pattern variant.
    Where(Box<crate::ast::expressions::ExprNode>),
}

#[derive(Clone, Debug)]
pub struct ShowStmt {
    pub kind: ShowStmtKind,
    pub db_name: Option<String>,
    pub table: Option<TableName>,
    pub user: Option<UserIdentity>,
    /// `SHOW GRANTS … USING role[, role]` role list. When set, grants are
    /// displayed for exactly these roles (TiDB `ShowStmt.Roles`).
    pub using_roles: Vec<UserIdentity>,
    pub full: bool,
    /// `SHOW … LIKE 'pat'` pattern (TiDB appends ` (pat)` to the column header).
    pub pattern: Option<String>,
    /// `DESC tbl col`: TiDB keeps the column apart from the LIKE pattern and
    /// matches it case-insensitively against `Field`.
    pub column: Option<String>,
    /// `SHOW … VARIABLES` scope (ignored by the other kinds).
    pub var_scope: ShowVarScope,
    /// `SHOW … [VARIABLES] LIKE|WHERE` filter (`SHOW COLUMNS|TABLES … WHERE`
    /// stores its row condition here too).
    pub filter: Option<ShowVarFilter>,
}

impl ShowStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        match self.kind {
            ShowStmtKind::Databases => ctx.write_str("SHOW DATABASES"),
            ShowStmtKind::Tables => {
                ctx.write_str("SHOW TABLES");
                if let Some(db) = &self.db_name {
                    ctx.write_str(" FROM ");
                    ctx.write_name(db);
                }
            }
            ShowStmtKind::Columns => {
                if self.full {
                    ctx.write_str("SHOW FULL COLUMNS FROM ");
                } else {
                    ctx.write_str("DESC ");
                }
                if let Some(table) = &self.table {
                    table.restore(ctx)?;
                }
                if let Some(column) = &self.column {
                    ctx.write_str(" ");
                    ctx.write_name(column);
                }
            }
            ShowStmtKind::Grants => {
                ctx.write_str("SHOW GRANTS");
                if let Some(user) = &self.user {
                    ctx.write_str(" FOR ");
                    user.restore(ctx)?;
                }
                if !self.using_roles.is_empty() {
                    ctx.write_str(" USING ");
                    for (i, role) in self.using_roles.iter().enumerate() {
                        if i > 0 {
                            ctx.write_str(", ");
                        }
                        role.restore(ctx)?;
                    }
                }
            }
            ShowStmtKind::CreateTable => {
                ctx.write_str("SHOW CREATE TABLE ");
                if let Some(table) = &self.table {
                    table.restore(ctx)?;
                }
            }
            ShowStmtKind::CreateView => {
                ctx.write_str("SHOW CREATE VIEW ");
                if let Some(table) = &self.table {
                    table.restore(ctx)?;
                }
            }
            ShowStmtKind::CreateSequence => {
                ctx.write_str("SHOW CREATE SEQUENCE ");
                if let Some(table) = &self.table {
                    table.restore(ctx)?;
                }
            }
            ShowStmtKind::CreateDatabase => {
                ctx.write_str("SHOW CREATE DATABASE ");
                if let Some(db) = &self.db_name {
                    ctx.write_name(db);
                }
            }
            ShowStmtKind::CreateUser => {
                ctx.write_str("SHOW CREATE USER ");
                if let Some(user) = &self.user {
                    user.restore(ctx)?;
                }
            }
            ShowStmtKind::Index => {
                ctx.write_str("SHOW INDEX FROM ");
                if let Some(table) = &self.table {
                    table.restore(ctx)?;
                }
            }
            ShowStmtKind::Charset => ctx.write_str("SHOW CHARSET"),
            ShowStmtKind::Collation => ctx.write_str("SHOW COLLATION"),
            ShowStmtKind::DdlJobs => ctx.write_str("ADMIN SHOW DDL JOBS"),
            ShowStmtKind::Bindings => ctx.write_str("SHOW BINDINGS"),
            ShowStmtKind::StatsLocked => ctx.write_str("SHOW STATS_LOCKED"),
            ShowStmtKind::StatsTopN => ctx.write_str("SHOW STATS_TOPN"),
            ShowStmtKind::StatsBuckets => ctx.write_str("SHOW STATS_BUCKETS"),
            ShowStmtKind::StatsHistograms => ctx.write_str("SHOW STATS_HISTOGRAMS"),
            ShowStmtKind::Warnings => ctx.write_str("SHOW WARNINGS"),
            ShowStmtKind::OpenTables => ctx.write_str("SHOW OPEN TABLES"),
            ShowStmtKind::Errors => ctx.write_str("SHOW ERRORS"),
            ShowStmtKind::Builtins => ctx.write_str("SHOW BUILTINS"),
            ShowStmtKind::TableStatus => ctx.write_str("SHOW TABLE STATUS"),
            ShowStmtKind::Engines => ctx.write_str("SHOW ENGINES"),
            ShowStmtKind::MasterStatus => ctx.write_str("SHOW MASTER STATUS"),
            ShowStmtKind::Privileges => ctx.write_str("SHOW PRIVILEGES"),
            ShowStmtKind::NextRowId => ctx.write_str("SHOW TABLE NEXT_ROW_ID"),
            ShowStmtKind::Variables => {
                ctx.write_str("SHOW ");
                if self.var_scope == ShowVarScope::Global {
                    ctx.write_str("GLOBAL ");
                }
                ctx.write_str("VARIABLES");
                match &self.filter {
                    Some(ShowVarFilter::Like(pattern)) => {
                        ctx.write_str(" LIKE ");
                        ctx.write_str(pattern);
                    }
                    Some(ShowVarFilter::Where(expr)) => {
                        ctx.write_str(" WHERE ");
                        expr.restore(ctx)?;
                    }
                    None => {}
                }
            }
        }
        Ok(())
    }
}

/// `CREATE [GLOBAL|SESSION] BINDING FOR <original> USING <bind>` (TiDB `CreateBindingStmt`).
///
/// TiDB also accepts `CREATE … BINDING FROM HISTORY USING PLAN DIGEST '<d>'`,
/// which rebuilds a binding from a plan recorded in the statement summary.
#[derive(Clone, Debug)]
pub struct CreateBindingStmt {
    pub original_sql: String,
    pub bind_sql: String,
    /// `CREATE GLOBAL BINDING` (domain-wide) vs plain session binding.
    pub global: bool,
    /// Plan digest of the `FROM HISTORY` form.
    pub plan_digest: Option<String>,
}

impl CreateBindingStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(if self.global {
            "CREATE GLOBAL BINDING "
        } else {
            "CREATE BINDING "
        });
        if let Some(digest) = &self.plan_digest {
            ctx.write_str("FROM HISTORY USING PLAN DIGEST ");
            ctx.write_str(digest);
            return Ok(());
        }
        ctx.write_str("FOR ");
        ctx.write_str(&self.original_sql);
        ctx.write_str(" USING ");
        ctx.write_str(&self.bind_sql);
        Ok(())
    }
}

/// `SET BINDING [DISABLED|ENABLED] FOR <original>` (TiDB `SetBindingStmt`).
#[derive(Clone, Debug)]
pub struct SetBindingStmt {
    pub original_sql: String,
    pub enabled: bool,
}

impl SetBindingStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(if self.enabled {
            "SET BINDING ENABLED FOR "
        } else {
            "SET BINDING DISABLED FOR "
        });
        ctx.write_str(&self.original_sql);
        Ok(())
    }
}

/// `DROP [GLOBAL|SESSION] BINDING FOR <original>` (TiDB `DropBindingStmt`).
#[derive(Clone, Debug)]
pub struct DropBindingStmt {
    pub original_sql: String,
    /// `DROP … BINDING FOR SQL DIGEST '<d>'` form.
    pub sql_digest: Option<String>,
    /// `DROP GLOBAL BINDING` vs plain session binding.
    pub global: bool,
}

impl DropBindingStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(if self.global {
            "DROP GLOBAL BINDING "
        } else {
            "DROP BINDING "
        });
        if let Some(digest) = &self.sql_digest {
            ctx.write_str("FOR SQL DIGEST ");
            ctx.write_str(digest);
            return Ok(());
        }
        ctx.write_str("FOR ");
        ctx.write_str(&self.original_sql);
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct UseStmt {
    pub db_name: String,
}

impl UseStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("USE ");
        ctx.write_name(&self.db_name);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum IsolationLevel {
    ReadCommitted,
    #[default]
    RepeatableRead,
    /// Accepted; SealDB maps to RR snapshot semantics (MVB).
    Serializable,
}

#[derive(Clone, Debug, Default)]
pub struct BeginStmt {
    pub pessimistic: bool,
    /// Isolation from `START TRANSACTION ISOLATION LEVEL ...`. `None` inherits
    /// the session default set by `SET TRANSACTION`.
    pub isolation: Option<IsolationLevel>,
    /// Access mode from `READ ONLY` / `READ WRITE`. `None` inherits the session default.
    pub read_only: Option<bool>,
    /// `START TRANSACTION [READ ONLY] AS OF TIMESTAMP <expr>`: raw expression
    /// text for a stale-read transaction (`None` for a normal `BEGIN`).
    pub as_of_ts: Option<String>,
}

impl BeginStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("BEGIN");
        if self.pessimistic {
            ctx.write_str(" PESSIMISTIC");
        }
        restore_txn_chars(ctx, self.isolation, self.read_only)?;
        if let Some(raw) = &self.as_of_ts {
            ctx.write_str(" AS OF TIMESTAMP ");
            ctx.write_str(raw);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
pub struct SetTxnStmt {
    /// `SET TRANSACTION ISOLATION LEVEL ...`. `None` leaves the session isolation unchanged.
    pub isolation: Option<IsolationLevel>,
    /// `SET TRANSACTION READ ONLY` / `READ WRITE`. `None` leaves the access mode unchanged.
    pub read_only: Option<bool>,
}

impl SetTxnStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("SET TRANSACTION");
        restore_txn_chars(ctx, self.isolation, self.read_only)?;
        Ok(())
    }
}

fn restore_txn_chars(
    ctx: &mut RestoreCtx,
    isolation: Option<IsolationLevel>,
    read_only: Option<bool>,
) -> Result<()> {
    if let Some(isolation) = isolation {
        ctx.write_str(" ISOLATION LEVEL ");
        ctx.write_str(match isolation {
            IsolationLevel::ReadCommitted => "READ COMMITTED",
            IsolationLevel::RepeatableRead => "REPEATABLE READ",
            IsolationLevel::Serializable => "SERIALIZABLE",
        });
    }
    if let Some(read_only) = read_only {
        ctx.write_str(if read_only {
            " READ ONLY"
        } else {
            " READ WRITE"
        });
    }
    Ok(())
}

#[derive(Clone, Debug, Default)]
pub struct CommitStmt {
    /// `COMMIT AND CHAIN` starts a new transaction with the same characteristics.
    pub chain: bool,
}

impl CommitStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("COMMIT");
        if self.chain {
            ctx.write_str(" AND CHAIN");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
pub struct RollbackStmt {
    /// `ROLLBACK TO SAVEPOINT name`. Full rollback when `None`.
    pub savepoint: Option<String>,
    /// `ROLLBACK AND CHAIN` starts a new transaction with the same characteristics.
    pub chain: bool,
}

impl RollbackStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("ROLLBACK");
        if self.chain {
            ctx.write_str(" AND CHAIN");
        }
        if let Some(name) = &self.savepoint {
            ctx.write_str(" TO ");
            ctx.write_name(name);
        }
        Ok(())
    }
}

/// `SAVEPOINT name` marker inside an open transaction.
#[derive(Clone, Debug)]
pub struct SavepointStmt {
    pub name: String,
}

impl SavepointStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("SAVEPOINT ");
        ctx.write_name(&self.name);
        Ok(())
    }
}

/// `RELEASE SAVEPOINT name` drops that marker and later ones.
#[derive(Clone, Debug)]
pub struct ReleaseSavepointStmt {
    pub name: String,
}

impl ReleaseSavepointStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("RELEASE SAVEPOINT ");
        ctx.write_name(&self.name);
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct PrepareStmt {
    pub name: String,
    pub sql: String,
}

impl PrepareStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("PREPARE ");
        ctx.write_name(&self.name);
        ctx.write_str(" FROM '");
        ctx.write_str(&self.sql);
        ctx.write_str("'");
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct ExecuteStmt {
    pub name: String,
    pub using: Vec<ExprNode>,
}

impl ExecuteStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("EXECUTE ");
        ctx.write_name(&self.name);
        if !self.using.is_empty() {
            ctx.write_str(" USING ");
            for (i, expr) in self.using.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(", ");
                }
                expr.restore(ctx)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct DeallocateStmt {
    pub name: String,
}

impl DeallocateStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("DEALLOCATE PREPARE ");
        ctx.write_name(&self.name);
        Ok(())
    }
}

/// `SET` / `SET SESSION` / `SET GLOBAL` scope (from sqlparser `ContextModifier`
/// or `@@GLOBAL.` / `@@SESSION.` object-name prefixes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SetVarScope {
    #[default]
    Session,
    Global,
}

#[derive(Clone, Debug)]
pub struct SetAssignment {
    pub name: String,
    pub value: String,
    pub scope: SetVarScope,
}

#[derive(Clone, Debug)]
pub struct SetStmt {
    pub assignments: Vec<SetAssignment>,
}

impl SetStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("SET ");
        for (i, a) in self.assignments.iter().enumerate() {
            if i > 0 {
                ctx.write_str(", ");
            }
            match a.scope {
                SetVarScope::Global => ctx.write_str("GLOBAL "),
                SetVarScope::Session => {}
            }
            ctx.write_str(&a.name);
            ctx.write_str(" = ");
            ctx.write_str(&a.value);
        }
        Ok(())
    }
}

/// `DO expr[, expr…]` — evaluate for side effects; no result set (MySQL/TiDB `DoStmt`).
#[derive(Clone, Debug)]
pub struct DoStmt {
    pub exprs: Vec<ExprNode>,
}

impl DoStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("DO ");
        for (i, expr) in self.exprs.iter().enumerate() {
            if i > 0 {
                ctx.write_str(", ");
            }
            expr.restore(ctx)?;
        }
        Ok(())
    }
}

/// `SET CHARACTER SET <charset>` (TiDB `SetCharsetStmt`).
#[derive(Clone, Debug)]
pub struct SetCharacterSetStmt {
    pub charset: String,
}

impl SetCharacterSetStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("SET CHARACTER SET ");
        ctx.write_str(&format!("'{}'", self.charset.replace('\'', "''")));
        Ok(())
    }
}

/// `SET PASSWORD [FOR user] = 'pwd'` (TiDB `SetPwdStmt`).
#[derive(Clone, Debug)]
pub struct SetPwdStmt {
    pub user: Option<UserIdentity>,
    pub password: String,
}

impl SetPwdStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("SET PASSWORD");
        if let Some(user) = &self.user {
            ctx.write_str(" FOR ");
            user.restore(ctx)?;
        }
        ctx.write_str(" = ");
        ctx.write_str(&format!("'{}'", self.password));
        Ok(())
    }
}

/// Flush target (TiDB `FlushStmtType` subset).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FlushStmtType {
    Privileges,
    Tables,
    Other,
}

/// `FLUSH PRIVILEGES` / `FLUSH TABLES` (TiDB `FlushStmt`).
#[derive(Clone, Debug)]
pub struct FlushStmt {
    pub tp: FlushStmtType,
    pub no_write_to_binlog: bool,
    /// `FLUSH TABLES ... WITH READ LOCK` (TiDB rejects it at execution).
    pub read_lock: bool,
}

impl FlushStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("FLUSH ");
        if self.no_write_to_binlog {
            ctx.write_str("NO_WRITE_TO_BINLOG ");
        }
        match self.tp {
            FlushStmtType::Privileges => ctx.write_str("PRIVILEGES"),
            FlushStmtType::Tables => ctx.write_str("TABLES"),
            FlushStmtType::Other => ctx.write_str("STATUS"),
        }
        if self.read_lock {
            ctx.write_str(" WITH READ LOCK");
        }
        Ok(())
    }
}

/// `SHUTDOWN` — request server exit (TiDB `ShutdownStmt`).
#[derive(Clone, Debug, Default)]
pub struct ShutdownStmt;

impl ShutdownStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("SHUTDOWN");
        Ok(())
    }
}

/// `KILL [CONNECTION|QUERY] id` (TiDB `KillStmt`).
#[derive(Clone, Debug)]
pub struct KillStmt {
    pub query: bool,
    pub connection_id: u64,
}

impl KillStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("KILL ");
        if self.query {
            ctx.write_str("QUERY ");
        } else {
            ctx.write_str("CONNECTION ");
        }
        ctx.write_str(&self.connection_id.to_string());
        Ok(())
    }
}

/// Lock mode for `LOCK TABLES` (TiDB `TableLock` / READ|WRITE).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TableLockType {
    Read,
    Write,
}

/// One entry in `LOCK TABLES t READ|WRITE`.
#[derive(Clone, Debug)]
pub struct TableLockItem {
    pub table: TableName,
    pub lock_type: TableLockType,
}

/// `LOCK TABLES t READ|WRITE[, …]` (TiDB `LockTablesStmt`).
#[derive(Clone, Debug)]
pub struct LockTablesStmt {
    pub table_locks: Vec<TableLockItem>,
}

impl LockTablesStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("LOCK TABLES ");
        for (i, item) in self.table_locks.iter().enumerate() {
            if i > 0 {
                ctx.write_str(", ");
            }
            item.table.restore(ctx)?;
            match item.lock_type {
                TableLockType::Read => ctx.write_str(" READ"),
                TableLockType::Write => ctx.write_str(" WRITE"),
            }
        }
        Ok(())
    }
}

/// `UNLOCK TABLES` / `ADMIN CLEANUP TABLE LOCK` (TiDB `CleanupTableLockStmt`).
#[derive(Clone, Debug)]
pub struct CleanupTableLockStmt {
    /// Empty = unlock every table held by the current session (`UNLOCK TABLES`).
    pub tables: Vec<TableName>,
}

impl CleanupTableLockStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        if self.tables.is_empty() {
            ctx.write_str("UNLOCK TABLES");
            return Ok(());
        }
        ctx.write_str("ADMIN CLEANUP TABLE LOCK ");
        for (i, table) in self.tables.iter().enumerate() {
            if i > 0 {
                ctx.write_str(", ");
            }
            table.restore(ctx)?;
        }
        Ok(())
    }
}

/// TiDB `LoadStatsStmt`: `LOAD STATS 'path'`.
#[derive(Clone, Debug)]
pub struct LoadStatsStmt {
    pub path: String,
}

impl LoadStatsStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("LOAD STATS ");
        ctx.write_str(&format!("'{}'", self.path.replace('\'', "''")));
        Ok(())
    }
}

/// TiDB `LockStatsStmt`: `LOCK STATS t[, …]`.
#[derive(Clone, Debug)]
pub struct LockStatsStmt {
    pub tables: Vec<TableName>,
}

impl LockStatsStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("LOCK STATS ");
        for (i, table) in self.tables.iter().enumerate() {
            if i > 0 {
                ctx.write_str(", ");
            }
            table.restore(ctx)?;
        }
        Ok(())
    }
}

/// TiDB `UnlockStatsStmt`: `UNLOCK STATS t[, …]`.
#[derive(Clone, Debug)]
pub struct UnlockStatsStmt {
    pub tables: Vec<TableName>,
}

impl UnlockStatsStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("UNLOCK STATS ");
        for (i, table) in self.tables.iter().enumerate() {
            if i > 0 {
                ctx.write_str(", ");
            }
            table.restore(ctx)?;
        }
        Ok(())
    }
}

/// TiDB `AddStatsExtendedStmt`: `ALTER TABLE t ADD STATS_EXTENDED name
/// correlation(col, …)`.
#[derive(Clone, Debug)]
pub struct AddStatsExtendedStmt {
    pub table: TableName,
    pub name: String,
    /// TiDB `StatsTypeCorrelation` is the only supported kind; the columns
    /// keep their written order (duplicates are rejected at execution time).
    pub columns: Vec<String>,
}

impl AddStatsExtendedStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("ALTER TABLE ");
        self.table.restore(ctx)?;
        ctx.write_str(" ADD STATS_EXTENDED ");
        ctx.write_str(&self.name);
        ctx.write_str(" correlation(");
        for (i, column) in self.columns.iter().enumerate() {
            if i > 0 {
                ctx.write_str(", ");
            }
            ctx.write_str(column);
        }
        ctx.write_str(")");
        Ok(())
    }
}

/// TiDB `DropStatsExtendedStmt`: `ALTER TABLE t DROP STATS_EXTENDED name`.
#[derive(Clone, Debug)]
pub struct DropStatsExtendedStmt {
    pub table: TableName,
    pub name: String,
}

impl DropStatsExtendedStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("ALTER TABLE ");
        self.table.restore(ctx)?;
        ctx.write_str(" DROP STATS_EXTENDED ");
        ctx.write_str(&self.name);
        Ok(())
    }
}

/// TiDB `AdminReloadStatsExtendedStmt`: `ADMIN RELOAD STATS_EXTENDED`.
#[derive(Clone, Debug)]
pub struct AdminReloadStatsExtendedStmt;

impl AdminReloadStatsExtendedStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("ADMIN RELOAD STATS_EXTENDED");
        Ok(())
    }
}

/// `OPTIMIZE TABLE t[, …]` (TiDB `OptimizeTableStmt`) — MVB status-row no-op.
#[derive(Clone, Debug)]
pub struct OptimizeTableStmt {
    pub tables: Vec<TableName>,
}

impl OptimizeTableStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("OPTIMIZE TABLE ");
        for (i, table) in self.tables.iter().enumerate() {
            if i > 0 {
                ctx.write_str(", ");
            }
            table.restore(ctx)?;
        }
        Ok(())
    }
}

/// `REPAIR TABLE t[, …]` MySQL-style status rows (mapped to TiDB `RepairTableStmt`).
#[derive(Clone, Debug)]
pub struct RepairTableStmt {
    pub tables: Vec<TableName>,
}

impl RepairTableStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("REPAIR TABLE ");
        for (i, table) in self.tables.iter().enumerate() {
            if i > 0 {
                ctx.write_str(", ");
            }
            table.restore(ctx)?;
        }
        Ok(())
    }
}

/// One `old TO new` pair in `RENAME USER`.
#[derive(Clone, Debug)]
pub struct UserToUser {
    pub old_user: UserIdentity,
    pub new_user: UserIdentity,
}

/// `RENAME USER 'u'@'%' TO 'v'@'%'` (TiDB `RenameUserStmt`).
#[derive(Clone, Debug)]
pub struct RenameUserStmt {
    pub user_to_users: Vec<UserToUser>,
}

impl RenameUserStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("RENAME USER ");
        for (i, pair) in self.user_to_users.iter().enumerate() {
            if i > 0 {
                ctx.write_str(", ");
            }
            pair.old_user.restore(ctx)?;
            ctx.write_str(" TO ");
            pair.new_user.restore(ctx)?;
        }
        Ok(())
    }
}

/// `BINLOG '…'` (TiDB `BinlogStmt`) — accepted no-op.
#[derive(Clone, Debug)]
pub struct BinlogStmt {
    pub payload: String,
}

impl BinlogStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("BINLOG ");
        ctx.write_str(&format!("'{}'", self.payload));
        Ok(())
    }
}

/// TiDB `CHANGE PUMP/DRAINER …` (TiDB `ChangeStmt`) — accepted no-op.
#[derive(Clone, Debug)]
pub struct ChangeStmt {
    pub node_type: String,
    pub state: String,
    pub node_id: String,
}

impl ChangeStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("CHANGE ");
        ctx.write_str(&self.node_type);
        ctx.write_str(" TO NODE_STATE = ");
        ctx.write_str(&format!("'{}'", self.state));
        ctx.write_str(" FOR NODE_ID ");
        ctx.write_str(&format!("'{}'", self.node_id));
        Ok(())
    }
}

/// `ALTER INSTANCE RELOAD TLS` (TiDB `AlterInstanceStmt`) — accepted no-op.
#[derive(Clone, Debug, Default)]
pub struct AlterInstanceStmt {
    pub reload_tls: bool,
    pub no_rollback_on_error: bool,
}

impl AlterInstanceStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("ALTER INSTANCE");
        if self.reload_tls {
            ctx.write_str(" RELOAD TLS");
        }
        if self.no_rollback_on_error {
            ctx.write_str(" NO ROLLBACK ON ERROR");
        }
        Ok(())
    }
}

/// `TRACE [PLAN [TARGET=…]] [FORMAT=…] stmt` (TiDB `TraceStmt`).
#[derive(Clone, Debug)]
pub struct TraceStmt {
    pub format: String,
    pub trace_plan: bool,
    /// `TRACE PLAN TARGET='estimation'|'optimizer'|'debug'` payload.
    pub target: String,
    pub stmt_sql: String,
}

impl TraceStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("TRACE ");
        if self.trace_plan {
            ctx.write_str("PLAN ");
            if !self.target.is_empty() {
                ctx.write_str("TARGET = ");
                ctx.write_str(&format!("'{}'", self.target));
                ctx.write_str(" ");
            }
        }
        if !self.trace_plan && !self.format.is_empty() && !self.format.eq_ignore_ascii_case("row") {
            ctx.write_str("FORMAT = ");
            ctx.write_str(&format!("'{}'", self.format));
            ctx.write_str(" ");
        }
        ctx.write_str(&self.stmt_sql);
        Ok(())
    }
}

/// `PLAN REPLAYER LOAD/DUMP/CAPTURE …` (TiDB `PlanReplayerStmt`) — accepted no-op.
#[derive(Clone, Debug)]
pub struct PlanReplayerStmt {
    pub load: bool,
    pub capture: bool,
    pub remove: bool,
    pub analyze: bool,
    pub file: String,
    pub sql_digest: String,
    pub plan_digest: String,
    pub stmt_sql: String,
}

impl PlanReplayerStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        if self.load {
            ctx.write_str("PLAN REPLAYER LOAD ");
            ctx.write_str(&format!("'{}'", self.file));
            return Ok(());
        }
        if self.capture {
            if self.remove {
                ctx.write_str("PLAN REPLAYER CAPTURE REMOVE ");
            } else {
                ctx.write_str("PLAN REPLAYER CAPTURE ");
            }
            ctx.write_str(&format!("'{}' '{}'", self.sql_digest, self.plan_digest));
            return Ok(());
        }
        ctx.write_str("PLAN REPLAYER DUMP ");
        if self.analyze {
            ctx.write_str("EXPLAIN ANALYZE ");
        }
        if !self.file.is_empty() {
            ctx.write_str(&format!("'{}'", self.file));
        } else {
            ctx.write_str(&self.stmt_sql);
        }
        Ok(())
    }
}

/// TiDB `BRIEStmt` (`BACKUP` / `RESTORE` …) — accepted no-op.
#[derive(Clone, Debug)]
pub struct BRIEStmt {
    pub raw_sql: String,
}

impl BRIEStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}

/// TiDB `ImportIntoStmt` — accepted no-op.
#[derive(Clone, Debug)]
pub struct ImportIntoStmt {
    pub raw_sql: String,
}

impl ImportIntoStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}

/// TiDB `SplitRegionStmt` — accepted no-op.
#[derive(Clone, Debug)]
pub struct SplitRegionStmt {
    pub raw_sql: String,
}

impl SplitRegionStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}

/// TiDB `DistributeTableStmt` — accepted no-op.
#[derive(Clone, Debug)]
pub struct DistributeTableStmt {
    pub raw_sql: String,
}

impl DistributeTableStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}

/// TiDB `DROP STATS <table_list>`: remove every table's statistics so the
/// optimizer falls back to pseudo estimates.
#[derive(Clone, Debug)]
pub struct DropStatsStmt {
    pub tables: Vec<TableName>,
}

impl DropStatsStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("DROP STATS ");
        for (i, table) in self.tables.iter().enumerate() {
            if i > 0 {
                ctx.write_str(", ");
            }
            table.restore(ctx)?;
        }
        Ok(())
    }
}

/// TiDB `CompactTableStmt` (`ALTER TABLE … COMPACT`) — metadata-only no-op in
/// SealDB, but the table and optional partition list drive TiDB's errors
/// (1046/1146, 1105 for a non-partitioned table, 1735 for an unknown partition)
/// and the "no tiflash replica" warning.
#[derive(Clone, Debug)]
pub struct CompactTableStmt {
    pub table: TableName,
    /// `PARTITION (p1, p2)` / `PARTITION p1, p2`; empty compacts the whole table.
    pub partitions: Vec<String>,
    pub raw_sql: String,
}

impl CompactTableStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}

/// TiDB `RecommendIndexStmt` — accepted no-op.
#[derive(Clone, Debug)]
pub struct RecommendIndexStmt {
    pub raw_sql: String,
}

impl RecommendIndexStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}

/// TiDB `CalibrateResourceStmt` — accepted no-op.
#[derive(Clone, Debug)]
pub struct CalibrateResourceStmt {
    pub raw_sql: String,
}

impl CalibrateResourceStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}

/// TiDB `FlashBackTableStmt` — accepted no-op.
#[derive(Clone, Debug)]
pub struct FlashBackTableStmt {
    pub raw_sql: String,
}

impl FlashBackTableStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}

/// TiDB `FlashBackDatabaseStmt` — accepted no-op.
#[derive(Clone, Debug)]
pub struct FlashBackDatabaseStmt {
    pub raw_sql: String,
}

impl FlashBackDatabaseStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}

/// TiDB `FlashBackToTimestampStmt` — accepted no-op.
#[derive(Clone, Debug)]
pub struct FlashBackToTimestampStmt {
    pub raw_sql: String,
}

impl FlashBackToTimestampStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}

/// TiDB `RecoverTableStmt` — accepted no-op.
#[derive(Clone, Debug)]
pub struct RecoverTableStmt {
    pub raw_sql: String,
}

impl RecoverTableStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}

/// TiDB `DropPlacementPolicyStmt` — accepted no-op.
#[derive(Clone, Debug)]
pub struct DropPlacementPolicyStmt {
    pub raw_sql: String,
}

impl DropPlacementPolicyStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}

/// TiDB `CreatePlacementPolicyStmt` — accepted no-op.
#[derive(Clone, Debug)]
pub struct CreatePlacementPolicyStmt {
    pub raw_sql: String,
}

/// TiDB `AlterPlacementPolicyStmt` (`ALTER PLACEMENT POLICY …`) — accepted
/// no-op: SealDB records policies only as opaque names.
#[derive(Clone, Debug)]
pub struct AlterPlacementPolicyStmt {
    pub raw_sql: String,
}

impl AlterPlacementPolicyStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}

impl CreatePlacementPolicyStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}

/// TiDB `CreateResourceGroupStmt`: `CREATE RESOURCE GROUP <name> …`.
#[derive(Clone, Debug)]
pub struct CreateResourceGroupStmt {
    pub name: String,
    pub raw_sql: String,
}

impl CreateResourceGroupStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}

/// TiDB `DropResourceGroupStmt`: `DROP RESOURCE GROUP [IF EXISTS] <name>`.
#[derive(Clone, Debug)]
pub struct DropResourceGroupStmt {
    pub name: String,
    pub if_exists: bool,
    pub raw_sql: String,
}

impl DropResourceGroupStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}

/// TiDB `AlterResourceGroupStmt`: `ALTER RESOURCE GROUP <name> RU_PER_SEC = …`.
#[derive(Clone, Debug)]
pub struct AlterResourceGroupStmt {
    pub name: String,
    pub raw_sql: String,
}

impl AlterResourceGroupStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}

/// TiDB `SetResourceGroupStmt`: `SET RESOURCE GROUP <name>`.
#[derive(Clone, Debug)]
pub struct SetResourceGroupStmt {
    pub raw_sql: String,
}

impl SetResourceGroupStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}

/// TiDB `AddQueryWatchStmt` — accepted no-op.
#[derive(Clone, Debug)]
pub struct AddQueryWatchStmt {
    pub raw_sql: String,
}

impl AddQueryWatchStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}

/// TiDB `DropQueryWatchStmt` — accepted no-op.
#[derive(Clone, Debug)]
pub struct DropQueryWatchStmt {
    pub raw_sql: String,
}

impl DropQueryWatchStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str(&self.raw_sql);
        Ok(())
    }
}
