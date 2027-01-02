use super::dml::{SelectStmt, SetOprStmt};
use crate::format::RestoreCtx;
use sealdb_errno::Result;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TableName {
    pub schema: Option<String>,
    pub name: String,
    /// Physical table name when `name` is an alias (`t t1` → name=t1, physical=t).
    pub physical: Option<String>,
    /// `USE INDEX` / `FORCE INDEX` names (TiDB index hints on the table factor).
    pub use_indexes: Vec<String>,
    /// A `USE INDEX` / `FORCE INDEX` hint was written (an empty list means the
    /// statement forbids every index, `USE INDEX()`).
    pub use_index_hint: bool,
    /// `IGNORE INDEX` names.
    pub ignore_indexes: Vec<String>,
    /// An `IGNORE INDEX` hint was written (an empty list forbids every index).
    pub ignore_index_hint: bool,
    /// `FROM t PARTITION (p2, p1)` name filter (definition order after resolve).
    pub partition_names: Vec<String>,
    /// `FROM t AS OF TIMESTAMP <expr>` stale read: raw expression text.
    pub as_of_ts: Option<String>,
    /// `/*+ INDEX_LOOKUP_PUSHDOWN(t, idx…) */` selected a supported index path
    /// that should render as TiDB `LocalIndexLookUp` under `IndexLookUp`.
    pub index_lookup_pushdown: bool,
    /// `/*+ NO_INDEX_LOOKUP_PUSHDOWN(t) */` forbids push-down for this table
    /// (wins over the hint and over `tidb_index_lookup_pushdown_policy`).
    pub no_index_lookup_pushdown: bool,
    /// `LATERAL` derived table (`FROM t1, LATERAL (SELECT …) dt`): the right
    /// side may reference columns of the preceding FROM items.
    pub lateral: bool,
    /// `TABLESAMPLE REGIONS()` on this table factor (TiDB region sampling).
    pub tablesample_regions: bool,
    /// Set when a simple view was inlined in place of this table factor.
    pub from_merged_view: bool,
    /// Set on table references originating from a view body: they always
    /// resolve against the permanent catalog, never a session temporary table
    /// that shadows the same `(schema, name)`.
    pub permanent: bool,
}

impl TableName {
    pub fn new(schema: Option<String>, name: impl Into<String>) -> Self {
        Self {
            schema,
            name: name.into(),
            physical: None,
            use_indexes: Vec::new(),
            use_index_hint: false,
            ignore_indexes: Vec::new(),
            ignore_index_hint: false,
            partition_names: Vec::new(),
            as_of_ts: None,
            index_lookup_pushdown: false,
            no_index_lookup_pushdown: false,
            lateral: false,
            tablesample_regions: false,
            from_merged_view: false,
            permanent: false,
        }
    }

    /// Name used for infoschema / storage lookup.
    pub fn resolve_name(&self) -> &str {
        self.physical.as_deref().unwrap_or(&self.name)
    }

    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        if let Some(db) = ctx.view_db().map(str::to_string) {
            // TiDB view restore always qualifies the table and prints the
            // physical name followed by the user alias.
            let schema = self.schema.as_deref().unwrap_or(&db);
            ctx.write_name(schema);
            ctx.write_str(".");
            match &self.physical {
                Some(physical) => {
                    ctx.write_name(physical);
                    ctx.write_str(" AS ");
                    ctx.write_name(&self.name);
                }
                None => ctx.write_name(&self.name),
            }
            return Ok(());
        }
        if let Some(db) = ctx.qualify_db().map(str::to_string) {
            // Binding text qualifies the table with the default database when
            // one is known and keeps the index hints the binding relies on.
            // With no default database only an explicit schema is written.
            let schema = self.schema.as_deref().unwrap_or(&db);
            if !schema.is_empty() {
                ctx.write_name(schema);
                ctx.write_str(".");
            }
            match &self.physical {
                Some(physical) => {
                    ctx.write_name(physical);
                    ctx.write_str(" AS ");
                    ctx.write_name(&self.name);
                }
                None => ctx.write_name(&self.name),
            }
            if self.use_index_hint {
                ctx.write_str(" USE INDEX (");
                for (i, index) in self.use_indexes.iter().enumerate() {
                    if i > 0 {
                        ctx.write_str(", ");
                    }
                    ctx.write_name(index);
                }
                ctx.write_str(")");
            }
            if self.ignore_index_hint {
                ctx.write_str(" IGNORE INDEX (");
                for (i, index) in self.ignore_indexes.iter().enumerate() {
                    if i > 0 {
                        ctx.write_str(", ");
                    }
                    ctx.write_name(index);
                }
                ctx.write_str(")");
            }
            return Ok(());
        }
        if let Some(schema) = &self.schema {
            ctx.write_name(schema);
            ctx.write_str(".");
        }
        ctx.write_name(&self.name);
        Ok(())
    }

    pub fn qualified(&self, default_schema: &str) -> (String, String) {
        let schema = self
            .schema
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| default_schema.to_string());
        (schema, self.resolve_name().to_string())
    }
}

/// MySQL `FIRST` / `AFTER col` placement for ADD/CHANGE/MODIFY COLUMN.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum ColumnPosition {
    #[default]
    None,
    First,
    After(String),
}

impl ColumnPosition {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        match self {
            ColumnPosition::None => Ok(()),
            ColumnPosition::First => {
                ctx.write_str(" FIRST");
                Ok(())
            }
            ColumnPosition::After(name) => {
                ctx.write_str(" AFTER ");
                ctx.write_name(name);
                Ok(())
            }
        }
    }
}

/// A column `DEFAULT` clause. `is_expr` mirrors TiDB `ColumnInfo.DefaultIsExpr`
/// so the DDL layer never has to decode a marker out of the SQL text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ColumnDefault {
    /// Restored SQL text without the surrounding parentheses of an expression
    /// default.
    pub text: String,
    /// True for `DEFAULT <function call>` / `DEFAULT (<expr>)` expression
    /// defaults evaluated per row instead of pinned literals.
    pub is_expr: bool,
}

impl ColumnDefault {
    pub fn restore(&self, ctx: &mut RestoreCtx) {
        if self.is_expr {
            ctx.write_str("(");
            ctx.write_str(&self.text);
            ctx.write_str(")");
        } else {
            ctx.write_str(&self.text);
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ColumnDef {
    pub name: String,
    pub type_name: String,
    /// Per-member binary-literal flags for `ENUM`/`SET` column types; the
    /// member labels keep their raw bytes until DDL decodes them from the
    /// column charset.
    pub binary_literal_members: Vec<bool>,
    /// `DEFAULT <expr>` kept as restored SQL text (evaluated on insert /
    /// `ALTER TABLE ADD COLUMN` backfill).
    pub default: Option<ColumnDefault>,
    /// `GENERATED ALWAYS AS (expr) [VIRTUAL|STORED]`; the expression is kept
    /// as restored SQL text so ColumnDef stays Eq/PartialEq.
    pub generated: Option<GeneratedColumn>,
    /// `AUTO_INCREMENT` column option (MySQL/TiDB).
    pub auto_increment: bool,
    /// TiDB `AUTO_RANDOM[(shard_bits[, range_bits])]`: the number of high bits
    /// XOR-shuffled with a random value (`None` = not an auto-random column).
    pub auto_random: Option<u32>,
    /// `AUTO_RANDOM(shard_bits, range_bits)`: the number of bits reserved for
    /// the whole id (sign + sign bit + shard + incremental). `None` means the
    /// clause did not spell it (TiDB default 64).
    pub auto_random_range: Option<u32>,
    /// Explicit `NOT NULL` (or PRIMARY KEY implied) column option.
    pub not_null: bool,
    /// Explicit `NULL` column option (TiDB `hasNullFlag`); a primary key
    /// column declared `NULL` is rejected with 1171.
    pub explicit_null: bool,
    /// The `PRIMARY KEY` was declared on this column (`id int primary key`),
    /// as opposed to a table-level `PRIMARY KEY (id)` constraint. TiDB sets
    /// `PriKeyFlag` while processing column options in this case, which makes
    /// `DEFAULT NULL` report 1067 instead of 1171.
    pub inline_primary_key: bool,
    /// Column `CHARACTER SET <name>` (TiDB `FieldType.Charset`).
    pub charset: Option<String>,
    /// Column `COLLATE <name>` (TiDB `FieldType.Collate`).
    pub collate: Option<String>,
    /// Column `COMMENT '<text>'` (TiDB `ColumnInfo.Comment`).
    pub comment: Option<String>,
    /// MySQL `ZEROFILL` column attribute: the parser bridge strips the
    /// keyword from the type and records it here.
    pub zerofill: bool,
    /// MySQL `BINARY` column attribute (`VARCHAR(10) BINARY`): switches the
    /// column to the `_bin` collation of its charset.
    pub binary_attr: bool,
    /// Column `ON UPDATE <expr>` (TiDB `ColumnOptionOnUpdate`); only
    /// `CURRENT_TIMESTAMP` matching the column fsp is accepted.
    pub on_update: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GeneratedColumn {
    pub expr: String,
    pub stored: bool,
}

impl ColumnDef {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_name(&self.name);
        ctx.write_str(" ");
        ctx.write_str(&self.type_name);
        if let Some(charset) = &self.charset {
            ctx.write_str(" CHARACTER SET ");
            ctx.write_str(charset);
        }
        if let Some(collate) = &self.collate {
            ctx.write_str(" COLLATE ");
            ctx.write_str(collate);
        }
        if self.binary_attr {
            ctx.write_str(" BINARY");
        }
        if self.zerofill {
            ctx.write_str(" ZEROFILL");
        }
        if let Some(default) = &self.default {
            ctx.write_str(" DEFAULT ");
            default.restore(ctx);
        }
        if let Some(on_update) = &self.on_update {
            ctx.write_str(" ON UPDATE ");
            ctx.write_str(on_update);
        }
        if let Some(g) = &self.generated {
            ctx.write_str(" GENERATED ALWAYS AS (");
            ctx.write_str(&g.expr);
            ctx.write_str(if g.stored { ") STORED" } else { ") VIRTUAL" });
        }
        if self.not_null {
            ctx.write_str(" NOT NULL");
        }
        if self.auto_increment {
            ctx.write_str(" AUTO_INCREMENT");
        }
        if let Some(bits) = self.auto_random {
            // TiDB renders the option inside a `T` version comment so MySQL
            // clients ignore it.
            ctx.write_str(" /*T![auto_rand] AUTO_RANDOM(");
            ctx.write_str(&bits.to_string());
            if let Some(range) = self.auto_random_range {
                ctx.write_str(", ");
                ctx.write_str(&range.to_string());
            }
            ctx.write_str(") */");
        }
        if let Some(comment) = &self.comment {
            ctx.write_str(" COMMENT '");
            ctx.write_str(&comment.replace('\'', "''"));
            ctx.write_str("'");
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct CreateDatabaseStmt {
    pub if_not_exists: bool,
    pub name: String,
    /// `[DEFAULT] CHARACTER SET <name>` / `CHARSET [=] <name>`.
    pub charset: Option<String>,
    /// `[DEFAULT] COLLATE [=] <name>`.
    pub collate: Option<String>,
}

impl CreateDatabaseStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("CREATE DATABASE ");
        if self.if_not_exists {
            ctx.write_str("IF NOT EXISTS ");
        }
        ctx.write_name(&self.name);
        if let Some(charset) = &self.charset {
            ctx.write_str(" DEFAULT CHARACTER SET ");
            ctx.write_str(charset);
        }
        if let Some(collate) = &self.collate {
            ctx.write_str(" COLLATE ");
            ctx.write_str(collate);
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct DropDatabaseStmt {
    pub if_exists: bool,
    pub name: String,
}

impl DropDatabaseStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("DROP DATABASE ");
        if self.if_exists {
            ctx.write_str("IF EXISTS ");
        }
        ctx.write_name(&self.name);
        Ok(())
    }
}

/// `ALTER DATABASE db [CHARACTER SET [=] cs] [COLLATE [=] coll]` (TiDB `AlterDatabaseStmt`).
#[derive(Clone, Debug)]
pub struct AlterDatabaseStmt {
    /// Empty means alter the session current database.
    pub name: String,
    pub charset: Option<String>,
    pub collate: Option<String>,
    /// `PLACEMENT POLICY [=] <name>|DEFAULT` (TiDB
    /// `ModifySchemaDefaultPlacement`); SealDB accepts it without persisting.
    pub placement_policy: Option<String>,
}

impl AlterDatabaseStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("ALTER DATABASE");
        if !self.name.is_empty() {
            ctx.write_str(" ");
            ctx.write_name(&self.name);
        }
        if let Some(cs) = &self.charset {
            ctx.write_str(" CHARACTER SET ");
            ctx.write_str(cs);
        }
        if let Some(coll) = &self.collate {
            ctx.write_str(" COLLATE ");
            ctx.write_str(coll);
        }
        if let Some(policy) = &self.placement_policy {
            ctx.write_str(" PLACEMENT POLICY = ");
            ctx.write_str(policy);
        }
        Ok(())
    }
}

/// One key part of an index: a plain column or a TiDB expression index part
/// (`KEY idx ((`a` + `b` + 1))`, `UNIQUE KEY uk ((tidb_shard(`a`)), a)`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IndexPart {
    Column(String),
    /// MySQL prefix index part (`KEY idx (b(10))`): only the first `length`
    /// bytes of the column take part in the key (`model.IndexColumn.Length`).
    Prefix {
        name: String,
        length: i32,
    },
    /// TiDB expression index part. The text is `field.Text()` spelling, which
    /// is what `SHOW CREATE TABLE` / `information_schema.tidb_indexes` render.
    Expression(String),
}

impl IndexPart {
    pub fn column(name: impl Into<String>) -> Self {
        Self::Column(name.into())
    }

    pub fn prefix(name: impl Into<String>, length: i32) -> Self {
        Self::Prefix {
            name: name.into(),
            length,
        }
    }

    pub fn expression(text: impl Into<String>) -> Self {
        Self::Expression(text.into())
    }

    /// Column name for a plain (or prefix) part, `None` for an expression part.
    pub fn column_name(&self) -> Option<&str> {
        match self {
            Self::Column(name) | Self::Prefix { name, .. } => Some(name),
            Self::Expression(_) => None,
        }
    }

    /// Prefix length of a `col(N)` key part (`-1` for a full-column part).
    pub fn prefix_length(&self) -> i32 {
        match self {
            Self::Prefix { length, .. } => *length,
            _ => -1,
        }
    }

    /// Expression text for an expression part.
    pub fn as_expression(&self) -> Option<&str> {
        match self {
            Self::Column(_) | Self::Prefix { .. } => None,
            Self::Expression(text) => Some(text),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IndexDef {
    pub name: String,
    pub columns: Vec<IndexPart>,
    pub unique: bool,
    /// `COMMENT '<text>'` index option (TiDB `IndexInfo.Comment`).
    pub comment: Option<String>,
    pub primary: bool,
    /// TiDB `GLOBAL` index option on a partitioned table: the index spans every
    /// partition instead of being partitioned alongside the table.
    pub global: bool,
    /// TiDB `PRIMARY KEY (...) NONCLUSTERED`: the PK is a secondary index.
    pub nonclustered: bool,
    /// TiDB `PRIMARY KEY (...) CLUSTERED`: the PK is the row handle even when
    /// `tidb_enable_clustered_index` would otherwise keep it secondary.
    pub clustered: bool,
    /// TiDB `INVISIBLE` index option: the optimizer ignores the index unless a
    /// `USE INDEX` / `FORCE INDEX` hint names it.
    pub invisible: bool,
    /// TiDB partial index predicate (`UNIQUE KEY idx (c) WHERE <expr>`): only
    /// rows satisfying it take a key entry.
    pub where_clause: Option<String>,
    /// `FULLTEXT KEY (...)`: TiDB's InnoDB storage engine does not support it,
    /// so DDL drops the definition with warning 1214 instead of storing it.
    pub fulltext: bool,
    /// The name was derived from the key columns rather than written out. TiDB
    /// de-duplicates such names against the table (`e` → `e_2`) instead of
    /// reporting a duplicate key name.
    pub anonymous: bool,
    /// TiDB hypothetical index (`CREATE INDEX … TYPE HYPO`): only exists in
    /// metadata for plan experiments and is not maintained by DML.
    pub hypo: bool,
}

/// `FOREIGN KEY (a, b) REFERENCES t (c, d) ON UPDATE … ON DELETE …`.
///
/// Only the cascade flag of each referential action is kept: TiDB's
/// `Foreign_Key_Check` / `Foreign_Key_Cascade` planning distinguishes CASCADE
/// from the RESTRICT-like default, which is all EXPLAIN renders.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ForeignKeyDef {
    /// Constraint name; MySQL generates `<table>_ibfk_<n>` when omitted.
    pub name: String,
    pub columns: Vec<String>,
    pub ref_schema: Option<String>,
    pub ref_table: String,
    /// Referenced columns; empty means the referenced table's PRIMARY KEY.
    pub ref_columns: Vec<String>,
    pub on_update_cascade: bool,
    pub on_delete_cascade: bool,
    /// `SET NULL` / `SET DEFAULT` reference options. They only change
    /// diagnostics for now (they are rejected on generated columns); `CASCADE`
    /// keeps its execution path in the two flags above.
    pub on_update_set_null: bool,
    pub on_update_set_default: bool,
    pub on_update_restrict: bool,
    pub on_delete_set_null: bool,
    pub on_delete_set_default: bool,
    pub on_delete_restrict: bool,
}

impl IndexDef {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        if self.primary {
            ctx.write_str("PRIMARY KEY (");
        } else if self.unique {
            ctx.write_str("UNIQUE INDEX ");
            ctx.write_name(&self.name);
            ctx.write_str(" (");
        } else {
            ctx.write_str("INDEX ");
            ctx.write_name(&self.name);
            ctx.write_str(" (");
        }
        for (i, col) in self.columns.iter().enumerate() {
            if i > 0 {
                ctx.write_str(",");
            }
            match col {
                IndexPart::Column(name) => ctx.write_name(name),
                IndexPart::Prefix { name, length } => {
                    ctx.write_name(name);
                    ctx.write_str("(");
                    ctx.write_str(&length.to_string());
                    ctx.write_str(")");
                }
                // TiDB wraps an expression index part in an extra paren pair:
                // `KEY idx ((`a` + 1))`.
                IndexPart::Expression(text) => {
                    ctx.write_str("(");
                    ctx.write_str(text);
                    ctx.write_str(")");
                }
            }
        }
        ctx.write_str(")");
        // TiDB `SHOW CREATE TABLE` keeps the GLOBAL option behind a version
        // comment so MySQL clients ignore it.
        if self.global {
            ctx.write_str(" /*T![global_index] GLOBAL */");
        }
        if self.hypo {
            ctx.write_str(" /* HYPO INDEX */");
        }
        if let Some(predicate) = &self.where_clause {
            ctx.write_str(" WHERE ");
            ctx.write_str(predicate);
        }
        if let Some(comment) = &self.comment {
            ctx.write_str(" COMMENT '");
            ctx.write_str(&comment.replace('\'', "''"));
            ctx.write_str("'");
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PartitionType {
    Range,
    Hash,
    List,
    Key,
}

/// One scalar inside a LIST / LIST COLUMNS value row.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum ListLiteral {
    Null,
    /// Numeric literal text (`6`, `-1`, `18446744073709551615`).
    Number(String),
    /// Unescaped string / date-like literal content.
    String(String),
    /// Constant expression (e.g. `to_seconds('2020-09-28 17:03:38')`) evaluated
    /// when the partition definition is built.
    Expr(String),
}

/// One `VALUES IN` entry: `DEFAULT` or a value row (length 1 for plain LIST).
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum ListInEntry {
    Default,
    Row(Vec<ListLiteral>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PartitionDef {
    pub name: String,
    /// RANGE bound as written (integer or quoted string); `None` means
    /// MAXVALUE. Unused for HASH/KEY/LIST.
    pub less_than: Option<String>,
    /// RANGE COLUMNS extra bounds after the first `less_than` (`None` = MAXVALUE).
    pub extra_bounds: Vec<Option<String>>,
    /// LIST / LIST COLUMNS `VALUES IN (...)` entries (`DEFAULT` or value rows).
    pub in_values: Vec<ListInEntry>,
    /// `PARTITION p DEFAULT` shorthand (same as `VALUES IN (DEFAULT)`).
    pub list_default: bool,
    /// `ADD PARTITION (PARTITION p)` with no VALUES / DEFAULT clause.
    pub missing_bound: bool,
    /// `PARTITION p HISTORY` / `VALUES HISTORY` (SYSTEM_TIME only; TiDB 1480).
    pub values_history: bool,
    /// Optional `COMMENT '…'` on a HASH/KEY named partition.
    pub comment: Option<String>,
    /// Optional `PLACEMENT POLICY name` on a HASH/KEY named partition.
    pub placement_policy: Option<String>,
}

impl PartitionDef {
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            less_than: None,
            extra_bounds: Vec::new(),
            in_values: Vec::new(),
            list_default: false,
            missing_bound: false,
            values_history: false,
            comment: None,
            placement_policy: None,
        }
    }
}

/// One `idx GLOBAL|LOCAL` entry of TiDB `ALTER TABLE … PARTITION BY … UPDATE INDEXES (...)`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IndexUpdate {
    pub name: String,
    /// `true` for `GLOBAL`, `false` for `LOCAL`.
    pub global: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PartitionOption {
    pub tp: PartitionType,
    pub column: String,
    /// RANGE COLUMNS list; empty means a single `column` or an `expr` key.
    pub columns: Vec<String>,
    /// Non-column partition key such as `id % 4` or `id + 1`.
    pub expr: Option<String>,
    /// `RANGE COLUMNS(...)` / `LIST COLUMNS(...)` form (rendered with COLUMNS).
    pub range_columns: bool,
    pub defs: Vec<PartitionDef>,
    pub num: u64,
    /// TiDB accepts `SUBPARTITION BY` under RANGE/LIST then strips it; true when
    /// that clause was present so DDL can ignore it (HASH/KEY reject instead).
    pub subpartition_ignored: bool,
    /// `PARTITION BY LINEAR KEY/HASH`: TiDB warns 8200 and builds the ordinary
    /// (non-linear) partitioning.
    pub linear: bool,
    /// TiDB RANGE INTERVAL metadata (syntactic sugar expanded into `defs`).
    pub interval_expr: Option<String>,
    pub interval_first: Option<String>,
    pub interval_last: Option<String>,
    pub interval_null: bool,
    pub interval_maxvalue: bool,
    /// TiDB 8200 raised while expanding FIRST/LAST into partitions; DDL
    /// re-reports this message once the column types are known.
    pub interval_error: Option<String>,
}

impl PartitionOption {
    /// Render the clause after `PARTITION BY `.
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        match self.tp {
            PartitionType::Range if self.range_columns => ctx.write_str("RANGE COLUMNS"),
            PartitionType::Range => ctx.write_str("RANGE"),
            PartitionType::Hash => ctx.write_str("HASH"),
            PartitionType::List if self.range_columns => ctx.write_str("LIST COLUMNS"),
            PartitionType::List => ctx.write_str("LIST"),
            PartitionType::Key => ctx.write_str("KEY"),
        }
        ctx.write_str(" (");
        if let Some(expr) = &self.expr {
            ctx.write_str(expr);
        } else if self.columns.len() > 1 {
            for (i, col) in self.columns.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(", ");
                }
                ctx.write_name(col);
            }
        } else {
            ctx.write_name(&self.column);
        }
        ctx.write_str(")");
        if matches!(self.tp, PartitionType::Hash | PartitionType::Key) && self.defs.is_empty() {
            ctx.write_str(" PARTITIONS ");
            ctx.write_str(&self.num.to_string());
        } else {
            ctx.write_str(" (");
            for (i, def) in self.defs.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(", ");
                }
                ctx.write_str("PARTITION ");
                ctx.write_name(&def.name);
                if self.tp == PartitionType::Range {
                    ctx.write_str(" VALUES LESS THAN (");
                    match &def.less_than {
                        Some(v) => write_partition_bound(ctx, v),
                        None => ctx.write_str("MAXVALUE"),
                    }
                    for bound in &def.extra_bounds {
                        ctx.write_str(", ");
                        match bound {
                            Some(v) => write_partition_bound(ctx, v),
                            None => ctx.write_str("MAXVALUE"),
                        }
                    }
                    ctx.write_str(")");
                } else if self.tp == PartitionType::List {
                    if def.list_default && def.in_values.is_empty() {
                        ctx.write_str(" DEFAULT");
                    } else {
                        ctx.write_str(" VALUES IN (");
                        write_list_in_values(ctx, &def.in_values);
                        ctx.write_str(")");
                    }
                }
            }
            ctx.write_str(")");
        }
        Ok(())
    }
}

/// TiDB table TTL option (`TTL = col + INTERVAL 1 HOUR`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TtlInfo {
    /// Normalized Explain/SHOW form: `` `created_time` + INTERVAL 1 HOUR ``.
    pub expr: String,
    pub enable: bool,
    pub job_interval: String,
}

impl TtlInfo {
    pub fn new(expr: impl Into<String>) -> Self {
        Self {
            expr: expr.into(),
            enable: true,
            job_interval: "1h".to_string(),
        }
    }
}

/// One `CHECK (expr) [NOT] ENFORCED` constraint captured from a CREATE TABLE
/// definition. Table-level constraints carry no `column`; a column-level one
/// remembers the column it was attached to so DDL can reject a reference to any
/// other column (3813) and keep TiDB's declaration ordering.
#[derive(Clone, Debug)]
pub struct CheckDef {
    /// Explicit `CONSTRAINT <name>` — `None` (or empty) means anonymous.
    pub name: Option<String>,
    pub expr: String,
    pub enforced: bool,
    /// Column the CHECK was attached to; `None` for a table-level constraint.
    pub column: Option<String>,
}

#[derive(Clone, Debug)]
pub struct CreateTableStmt {
    pub if_not_exists: bool,
    /// `CREATE TEMPORARY TABLE`: a session-local table that shadows a
    /// permanent table of the same name.
    pub temporary: bool,
    /// `ON COMMIT DELETE ROWS` (TiDB global temporary tables): the table's
    /// rows are wiped when the transaction commits.
    pub on_commit_delete_rows: bool,
    pub table: TableName,
    pub cols: Vec<ColumnDef>,
    pub indices: Vec<IndexDef>,
    pub partition: Option<PartitionOption>,
    /// TiDB `TTL = …` table option.
    pub ttl: Option<TtlInfo>,
    /// TiDB `AFFINITY [=] '<table|partition|none|>'` table option.
    pub affinity: Option<String>,
    /// `FOREIGN KEY` constraints in definition order (TiDB `TableInfo.ForeignKeys`).
    pub foreign_keys: Vec<ForeignKeyDef>,
    /// Table-level `DEFAULT CHARSET = <name>` option.
    pub charset: Option<String>,
    /// Table-level `COLLATE = <name>` option.
    pub collate: Option<String>,
    /// Table-level `COMMENT [=] '<text>'` option (TiDB `TableInfo.Comment`).
    pub comment: Option<String>,
    /// TiDB `ReferTable` (`CREATE TABLE t LIKE src`).
    pub refer_table: Option<TableName>,
    /// TiDB `Select` (`CREATE TABLE t AS SELECT ...`).
    pub select: Option<Box<SelectStmt>>,
    /// TiDB `SHARD_ROW_ID_BITS = n` table option.
    pub shard_row_id_bits: Option<u32>,
    /// TiDB `PRE_SPLIT_REGIONS = n` table option.
    pub pre_split_regions: Option<u32>,
    /// TiDB `AUTO_ID_CACHE [=] n` table option, kept as raw digits so an
    /// out-of-range value reports 1105 instead of a parse error.
    pub auto_id_cache: Option<String>,
    /// TiDB `AUTO_RANDOM_BASE [=] n` table option.
    pub auto_random_base: Option<i64>,
    /// TiDB `AUTO_INCREMENT = n` table option: the first auto id, kept as raw
    /// digits so an out-of-range value is rejected instead of wrapping.
    pub auto_increment: Option<String>,
    /// `CHECK (expr) [NOT] ENFORCED` constraints stripped from the CREATE text.
    pub checks: Vec<CheckDef>,
    /// `PLACEMENT POLICY [=] 'name'` table option (TiDB).
    pub placement_policy: Option<String>,
}

impl CreateTableStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        if self.temporary {
            ctx.write_str("CREATE TEMPORARY TABLE ");
        } else {
            ctx.write_str("CREATE TABLE ");
        }
        if self.if_not_exists {
            ctx.write_str("IF NOT EXISTS ");
        }
        self.table.restore(ctx)?;
        if let Some(refer) = &self.refer_table {
            ctx.write_str(" LIKE ");
            refer.restore(ctx)?;
        } else if !self.cols.is_empty() || !self.indices.is_empty() {
            ctx.write_str(" (");
            for (i, col) in self.cols.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(",");
                }
                col.restore(ctx)?;
            }
            for index in &self.indices {
                ctx.write_str(",");
                index.restore(ctx)?;
            }
            ctx.write_str(")");
        }
        if let Some(affinity) = &self.affinity {
            ctx.write_str(" /*T![affinity] AFFINITY='");
            ctx.write_str(affinity);
            ctx.write_str("' */");
        }
        if let Some(part) = &self.partition {
            ctx.write_str(" PARTITION BY ");
            part.restore(ctx)?;
        }
        if let Some(select) = &self.select {
            ctx.write_str(" AS ");
            select.restore(ctx)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct DropTableStmt {
    pub if_exists: bool,
    pub tables: Vec<TableName>,
    /// TiDB `IsView`: `DROP VIEW` vs `DROP TABLE`.
    pub is_view: bool,
    /// `DROP TEMPORARY TABLE`: only session-local temporary tables.
    pub temporary: bool,
    /// `DROP GLOBAL TEMPORARY TABLE`: only global temporary tables.
    pub global_temporary: bool,
}

impl DropTableStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        if self.is_view {
            ctx.write_str("DROP VIEW ");
        } else if self.global_temporary {
            ctx.write_str("DROP GLOBAL TEMPORARY TABLE ");
        } else if self.temporary {
            ctx.write_str("DROP TEMPORARY TABLE ");
        } else {
            ctx.write_str("DROP TABLE ");
        }
        if self.if_exists {
            ctx.write_str("IF EXISTS ");
        }
        for (i, table) in self.tables.iter().enumerate() {
            if i > 0 {
                ctx.write_str(",");
            }
            table.restore(ctx)?;
        }
        Ok(())
    }
}

/// Sequence options shared by CREATE / ALTER SEQUENCE.
#[derive(Clone, Debug, Default)]
pub struct SequenceOptionSet {
    pub increment: Option<i64>,
    pub min_value: Option<i64>,
    pub max_value: Option<i64>,
    pub start: Option<i64>,
    /// `ALTER SEQUENCE … RESTART [WITH n]`: resets the current value without
    /// changing the sequence's stored `START WITH` (`start` holds the target
    /// when `WITH` was written).
    pub restart: bool,
    pub cache: Option<i64>,
    pub cycle: Option<bool>,
    /// `COMMENT 'text'` (stored in `SequenceInfo.comment`).
    pub comment: Option<String>,
    pub no_min: bool,
    pub no_max: bool,
    pub no_cache: bool,
}

/// TiDB `ast.CreateSequenceStmt`.
#[derive(Clone, Debug)]
pub struct CreateSequenceStmt {
    pub if_not_exists: bool,
    pub name: TableName,
    pub options: SequenceOptionSet,
}

impl CreateSequenceStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("CREATE SEQUENCE ");
        if self.if_not_exists {
            ctx.write_str("IF NOT EXISTS ");
        }
        self.name.restore(ctx)?;
        restore_seq_options(&self.options, ctx);
        Ok(())
    }
}

/// TiDB `ast.DropSequenceStmt`.
#[derive(Clone, Debug)]
pub struct DropSequenceStmt {
    pub if_exists: bool,
    pub sequences: Vec<TableName>,
}

impl DropSequenceStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("DROP SEQUENCE ");
        if self.if_exists {
            ctx.write_str("IF EXISTS ");
        }
        for (i, name) in self.sequences.iter().enumerate() {
            if i > 0 {
                ctx.write_str(", ");
            }
            name.restore(ctx)?;
        }
        Ok(())
    }
}

/// TiDB `ast.AlterSequenceStmt`.
#[derive(Clone, Debug)]
pub struct AlterSequenceStmt {
    pub if_exists: bool,
    pub name: TableName,
    pub options: SequenceOptionSet,
}

impl AlterSequenceStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("ALTER SEQUENCE ");
        if self.if_exists {
            ctx.write_str("IF EXISTS ");
        }
        self.name.restore(ctx)?;
        restore_seq_options(&self.options, ctx);
        Ok(())
    }
}

fn restore_seq_options(opts: &SequenceOptionSet, ctx: &mut RestoreCtx) {
    if let Some(v) = opts.increment {
        ctx.write_str(&format!(" INCREMENT BY {v}"));
    }
    if opts.no_min {
        ctx.write_str(" NO MINVALUE");
    } else if let Some(v) = opts.min_value {
        ctx.write_str(&format!(" MINVALUE {v}"));
    }
    if opts.no_max {
        ctx.write_str(" NO MAXVALUE");
    } else if let Some(v) = opts.max_value {
        ctx.write_str(&format!(" MAXVALUE {v}"));
    }
    if let Some(v) = opts.start {
        if opts.restart {
            ctx.write_str(&format!(" RESTART WITH {v}"));
        } else {
            ctx.write_str(&format!(" START WITH {v}"));
        }
    } else if opts.restart {
        ctx.write_str(" RESTART");
    }
    if opts.no_cache {
        ctx.write_str(" NOCACHE");
    } else if let Some(v) = opts.cache {
        ctx.write_str(&format!(" CACHE {v}"));
    }
    if let Some(cycle) = opts.cycle {
        ctx.write_str(if cycle { " CYCLE" } else { " NOCYCLE" });
    }
    if let Some(comment) = &opts.comment {
        ctx.write_str(&format!(" COMMENT '{}'", comment.replace('\'', "''")));
    }
}

/// TiDB `ast.CreateViewStmt`.
#[derive(Clone, Debug)]
pub struct CreateViewStmt {
    pub or_replace: bool,
    pub view_name: TableName,
    pub cols: Vec<String>,
    pub select: Box<SelectStmt>,
    /// Set operation body for `CREATE VIEW ... AS SELECT ... UNION ...`.
    /// `select` then holds the first arm (view column names / types come from it).
    pub select_set: Option<Box<SetOprStmt>>,
    pub algorithm: String,
    pub definer: String,
    pub security: String,
    pub check_option: String,
}

impl CreateViewStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("CREATE ");
        if self.or_replace {
            ctx.write_str("OR REPLACE ");
        }
        ctx.write_str("ALGORITHM = ");
        ctx.write_str(&self.algorithm);
        ctx.write_str(" DEFINER = ");
        ctx.write_str(&self.definer);
        ctx.write_str(" SQL SECURITY ");
        ctx.write_str(&self.security);
        ctx.write_str(" VIEW ");
        self.view_name.restore(ctx)?;
        if !self.cols.is_empty() {
            ctx.write_str(" (");
            for (i, col) in self.cols.iter().enumerate() {
                if i > 0 {
                    ctx.write_str(",");
                }
                ctx.write_name(col);
            }
            ctx.write_str(")");
        }
        ctx.write_str(" AS ");
        if let Some(set) = &self.select_set {
            set.restore(ctx)?;
        } else {
            self.select.restore(ctx)?;
        }
        if !self.check_option.is_empty() && !self.check_option.eq_ignore_ascii_case("NONE") {
            ctx.write_str(" WITH ");
            if !self.check_option.eq_ignore_ascii_case("CASCADED") {
                ctx.write_str(&self.check_option);
                ctx.write_str(" ");
            }
            ctx.write_str("CHECK OPTION");
        }
        Ok(())
    }
}

/// `TRUNCATE [TABLE] db.t` — empty the table, keep schema (TiDB `TruncateTableStmt`).
#[derive(Clone, Debug)]
pub struct TruncateTableStmt {
    pub table: TableName,
}

impl TruncateTableStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("TRUNCATE TABLE ");
        self.table.restore(ctx)
    }
}

#[derive(Clone, Debug)]
pub struct CreateIndexStmt {
    pub if_not_exists: bool,
    pub table: TableName,
    pub name: String,
    pub columns: Vec<IndexPart>,
    pub unique: bool,
    /// `COMMENT '<text>'` index option.
    pub comment: Option<String>,
    /// TiDB `GLOBAL`: partition-independent index on a partitioned table.
    pub global: bool,
    /// TiDB `INVISIBLE`: the optimizer ignores the new index.
    pub invisible: bool,
    /// TiDB partial index predicate (`... WHERE <predicate>`).
    pub where_clause: Option<String>,
    /// TiDB hypothetical index (`CREATE INDEX … TYPE HYPO`).
    pub hypo: bool,
}

impl CreateIndexStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("CREATE ");
        if self.unique {
            ctx.write_str("UNIQUE ");
        }
        ctx.write_str("INDEX ");
        if self.if_not_exists {
            ctx.write_str("IF NOT EXISTS ");
        }
        ctx.write_name(&self.name);
        ctx.write_str(" ON ");
        self.table.restore(ctx)?;
        ctx.write_str(" (");
        for (i, col) in self.columns.iter().enumerate() {
            if i > 0 {
                ctx.write_str(",");
            }
            match col {
                IndexPart::Column(name) => ctx.write_name(name),
                IndexPart::Prefix { name, length } => {
                    ctx.write_name(name);
                    ctx.write_str("(");
                    ctx.write_str(&length.to_string());
                    ctx.write_str(")");
                }
                IndexPart::Expression(text) => {
                    ctx.write_str("(");
                    ctx.write_str(text);
                    ctx.write_str(")");
                }
            }
        }
        ctx.write_str(")");
        if self.global {
            ctx.write_str(" /*T![global_index] GLOBAL */");
        }
        if self.hypo {
            ctx.write_str(" /* HYPO INDEX */");
        }
        if let Some(predicate) = &self.where_clause {
            ctx.write_str(" WHERE ");
            ctx.write_str(predicate);
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct DropIndexStmt {
    pub if_exists: bool,
    pub table: TableName,
    pub name: String,
}

impl DropIndexStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("DROP INDEX ");
        if self.if_exists {
            ctx.write_str("IF EXISTS ");
        }
        ctx.write_name(&self.name);
        ctx.write_str(" ON ");
        self.table.restore(ctx)?;
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub enum AlterTableSpec {
    AddColumn {
        if_not_exists: bool,
        column: ColumnDef,
        position: ColumnPosition,
    },
    DropColumn {
        if_exists: bool,
        name: String,
    },
    AddIndex(IndexDef),
    DropIndex {
        if_exists: bool,
        name: String,
    },
    /// `CHANGE [COLUMN] old new type` — rename and/or change the column type.
    ChangeColumn {
        old_name: String,
        new_name: String,
        type_name: String,
        /// Per-member binary-literal flags for `ENUM`/`SET` types.
        binary_literal_members: Vec<bool>,
        /// `DEFAULT <expr>` given with the new definition.
        default: Option<ColumnDefault>,
        /// `GENERATED ALWAYS AS (expr)` given with the new definition.
        generated: Option<GeneratedColumn>,
        /// `AUTO_RANDOM[(shard_bits[, range_bits])]` in the new definition.
        auto_random: Option<u32>,
        /// `AUTO_RANDOM(shard, range)` range bits in the new definition.
        auto_random_range: Option<u32>,
        /// `NOT NULL` (Some(true)) / `NULL` (Some(false)) in the definition.
        not_null: Option<bool>,
        /// `CHARACTER SET <name>` in the new definition.
        charset: Option<String>,
        /// `COLLATE <name>` in the new definition.
        collate: Option<String>,
        /// `COMMENT '<text>'` in the new definition.
        comment: Option<String>,
        /// `ZEROFILL` in the new definition.
        zerofill: bool,
        /// `BINARY` attribute in the new definition.
        binary_attr: bool,
        position: ColumnPosition,
    },
    /// `MODIFY [COLUMN] col type` — keep the name, change the type.
    ModifyColumn {
        name: String,
        type_name: String,
        /// Per-member binary-literal flags for `ENUM`/`SET` types.
        binary_literal_members: Vec<bool>,
        /// `DEFAULT <expr>` given with the new definition.
        default: Option<ColumnDefault>,
        /// `GENERATED ALWAYS AS (expr)` given with the new definition.
        generated: Option<GeneratedColumn>,
        /// `AUTO_RANDOM[(shard_bits[, range_bits])]` in the new definition.
        auto_random: Option<u32>,
        /// `AUTO_RANDOM(shard, range)` range bits in the new definition.
        auto_random_range: Option<u32>,
        /// `NOT NULL` (Some(true)) / `NULL` (Some(false)) in the definition.
        not_null: Option<bool>,
        /// `CHARACTER SET <name>` in the new definition.
        charset: Option<String>,
        /// `COLLATE <name>` in the new definition.
        collate: Option<String>,
        /// `COMMENT '<text>'` in the new definition.
        comment: Option<String>,
        /// `ZEROFILL` in the new definition.
        zerofill: bool,
        /// `BINARY` attribute in the new definition.
        binary_attr: bool,
        position: ColumnPosition,
    },
    /// `RENAME COLUMN old TO new`.
    RenameColumn {
        old_name: String,
        new_name: String,
    },
    /// `ALTER TABLE t RENAME TO` / `RENAME TABLE t TO`.
    RenameTable {
        new_name: TableName,
    },
    /// `RENAME TABLE a TO b, c TO d` — several renames applied by one DDL job.
    /// The pairs keep their written order; each source is resolved against the
    /// schema as it was before the statement (so swaps work).
    RenameTables(Vec<(TableName, TableName)>),
    /// `ALTER TABLE t AUTO_RANDOM_BASE = <n>` (TiDB `RebaseAutoRandomBase`).
    AutoRandomBase(i64),
    /// `ALTER TABLE t RENAME INDEX old TO new`.
    RenameIndex {
        old_name: String,
        new_name: String,
    },
    /// `ALTER TABLE t ALTER INDEX name [IN]VISIBLE`.
    AlterIndexVisibility {
        name: String,
        invisible: bool,
    },
    /// `ALGORITHM [=] DEFAULT|INSTANT|INPLACE|COPY` — accepted and ignored.
    Algorithm(String),
    /// `ALTER TABLE t CACHE` / `ALTER TABLE t NOCACHE` — cached-table toggle.
    /// TiDB keeps the flag in table metadata; the storage layer has no
    /// separate cache, so it is accepted and only tracked for `SHOW CREATE`.
    Cache {
        cached: bool,
    },
    /// `LOCK [=] DEFAULT|NONE|SHARED|EXCLUSIVE` — accepted and ignored.
    Lock(String),
    /// `ENGINE = InnoDB` / `ROW_FORMAT = DYNAMIC` table option in an
    /// `ALTER TABLE` spec list — accepted and ignored (storage-level only).
    TableOption {
        name: String,
        value: String,
    },
    /// `ADD PARTITION (PARTITION ...)` / `ADD PARTITION PARTITIONS n`.
    AddPartition {
        defs: Vec<PartitionDef>,
        /// `ADD PARTITION PARTITIONS n` (HASH/KEY); `None` for a definition list.
        count: Option<u64>,
    },
    /// `ALTER TABLE t PARTITION BY ... [UPDATE INDEXES (idx GLOBAL|LOCAL, …)]`.
    Repartition {
        option: PartitionOption,
        /// `UPDATE INDEXES (...)` overrides for individual indexes.
        update_indexes: Vec<IndexUpdate>,
    },
    /// `DROP PARTITION p0 [, p1 ...]`.
    DropPartition {
        if_exists: bool,
        names: Vec<String>,
    },
    /// `TRUNCATE PARTITION p0 [, p1 ...]`.
    TruncatePartition {
        names: Vec<String>,
    },
    /// `EXCHANGE PARTITION p WITH TABLE t`.
    ExchangePartition {
        partition: String,
        table: TableName,
    },
    /// `TTL = <expr>` / `TTL_ENABLE = 'ON'|'OFF'` / `TTL_JOB_INTERVAL = '1d'`
    /// (`AlterTTLInfo`).
    SetTtl {
        /// `TTL = <expr>` (`None` for an ENABLE / JOB_INTERVAL change).
        expr: Option<String>,
        enable: Option<bool>,
        job_interval: Option<String>,
    },
    /// `AFFINITY [=] '<table|partition|none|>'` table option.
    SetAffinity(String),
    /// `REMOVE PARTITIONING`.
    RemovePartitioning,
    /// `REORGANIZE PARTITION ... INTO (...)` (partitioned tables only).
    ReorganizePartition {
        names: Vec<String>,
        defs: Vec<PartitionDef>,
    },
    /// `COALESCE PARTITION n`.
    CoalescePartition(u64),
    /// `CONVERT TO CHARACTER SET <charset> [COLLATE <collation>]`: rewrite
    /// every string column to the target charset and re-check index lengths.
    ConvertCharset {
        charset: String,
        collate: Option<String>,
    },
    /// Unsupported partition maintenance (`CHECK`/`OPTIMIZE`/…) → DDL 8200.
    UnsupportedPartitionOp(String),
    /// `[WITH|WITHOUT] VALIDATION`: TiDB parses the clause, then warns 8200
    /// that the validation mode is unsupported.
    Validation {
        /// `true` for `WITH VALIDATION`, `false` for `WITHOUT VALIDATION`.
        with: bool,
    },
    /// `ORDER BY <cols>`: TiDB ignores the clause, warning 1105 when the
    /// table has a user-defined clustered index.
    OrderBy,
    /// `ANALYZE PARTITION p0 [, p1 …]`: TiDB accepts the statement and does
    /// nothing (partition stats are collected by `ANALYZE TABLE` instead).
    AnalyzePartition {
        names: Vec<String>,
    },
    /// `FIRST PARTITION LESS THAN (bound)` (INTERVAL tables).
    FirstPartition {
        bound: String,
    },
    /// `LAST PARTITION LESS THAN (bound)` (INTERVAL tables).
    LastPartition {
        bound: String,
    },
    /// `REMOVE TTL`.
    RemoveTtl,
    /// `ALTER [COLUMN] col SET DEFAULT <expr>` / `ALTER [COLUMN] col DROP DEFAULT`.
    AlterColumnDefault {
        name: String,
        /// The new default literal, `None` for `DROP DEFAULT`.
        default: Option<ColumnDefault>,
    },
    /// `ADD [CONSTRAINT name] FOREIGN KEY (cols) REFERENCES t (cols)`.
    AddForeignKey(ForeignKeyDef),
    /// `ADD [CONSTRAINT name] CHECK (expr) [[NOT] ENFORCED]`.
    AddCheck {
        /// Explicit constraint name, `None` for an anonymous one.
        name: Option<String>,
        /// Constraint expression text.
        expr: String,
        enforced: bool,
    },
    /// `ALTER CONSTRAINT <name> [[NOT] ENFORCED]`.
    AlterCheck {
        name: String,
        enforced: bool,
    },
    /// `DROP CONSTRAINT <name>`.
    DropCheck {
        name: String,
    },
    /// `DROP FOREIGN KEY <name>`: remove the constraint (the implicit index
    /// created for it stays unless dropped explicitly).
    DropForeignKey {
        /// Constraint name.
        name: String,
    },
    /// `ALTER TABLE t [PARTITION p] ATTRIBUTES [=] '<key=value, ...>'`; `DEFAULT`
    /// resets the attributes of the table or of the named partition.
    Attributes {
        /// Partition name, `None` for table-level attributes.
        partition: Option<String>,
        /// Raw attribute text (`key=value[, ...]`), `None` for `DEFAULT`.
        attributes: Option<String>,
    },
    /// `ALTER TABLE t [PARTITION p] PLACEMENT POLICY [=] <name>|DEFAULT`
    /// (TiDB `AlterTablePartitionPlacement`). `None` policy means `DEFAULT`.
    PartitionPlacementPolicy {
        partition: String,
        policy: Option<String>,
    },
    /// `ALTER TABLE t COMMENT [=] '<text>'` (TiDB `AlterTableComment`).
    TableComment(String),
    /// `ALTER TABLE t SET HYPO TIFLASH REPLICA <n>`: hypothetical TiFlash
    /// replica count used for plan experiments.
    HypoTiFlashReplica(u8),
}

impl AlterTableSpec {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        match self {
            AlterTableSpec::AddColumn {
                if_not_exists,
                column,
                position,
            } => {
                ctx.write_str("ADD COLUMN ");
                if *if_not_exists {
                    ctx.write_str("IF NOT EXISTS ");
                }
                column.restore(ctx)?;
                position.restore(ctx)
            }
            AlterTableSpec::DropColumn { if_exists, name } => {
                ctx.write_str("DROP COLUMN ");
                if *if_exists {
                    ctx.write_str("IF EXISTS ");
                }
                ctx.write_name(name);
                Ok(())
            }
            AlterTableSpec::AddIndex(index) => {
                ctx.write_str("ADD ");
                index.restore(ctx)
            }
            AlterTableSpec::DropIndex { if_exists, name } => {
                ctx.write_str("DROP INDEX ");
                if *if_exists {
                    ctx.write_str("IF EXISTS ");
                }
                ctx.write_name(name);
                Ok(())
            }
            AlterTableSpec::ChangeColumn {
                old_name,
                new_name,
                type_name,
                binary_literal_members: _,
                default,
                generated,
                auto_random,
                auto_random_range,
                not_null,
                charset,
                collate,
                comment,
                zerofill,
                binary_attr,
                position,
            } => {
                ctx.write_str("CHANGE COLUMN ");
                ctx.write_name(old_name);
                ctx.write_str(" ");
                ctx.write_name(new_name);
                ctx.write_str(" ");
                ctx.write_str(type_name);
                if let Some(charset) = charset {
                    ctx.write_str(" CHARACTER SET ");
                    ctx.write_str(charset);
                }
                if let Some(collate) = collate {
                    ctx.write_str(" COLLATE ");
                    ctx.write_str(collate);
                }
                if *binary_attr {
                    ctx.write_str(" BINARY");
                }
                if *zerofill {
                    ctx.write_str(" ZEROFILL");
                }
                if let Some(default) = default {
                    ctx.write_str(" DEFAULT ");
                    default.restore(ctx);
                }
                if let Some(generated) = generated {
                    ctx.write_str(" GENERATED ALWAYS AS (");
                    ctx.write_str(&generated.expr);
                    ctx.write_str(") ");
                    ctx.write_str(if generated.stored {
                        "STORED"
                    } else {
                        "VIRTUAL"
                    });
                }
                match not_null {
                    Some(true) => ctx.write_str(" NOT NULL"),
                    Some(false) => ctx.write_str(" NULL"),
                    None => {}
                }
                if let Some(comment) = comment {
                    ctx.write_str(" COMMENT '");
                    ctx.write_str(&comment.replace('\'', "''"));
                    ctx.write_str("'");
                }
                if let Some(bits) = auto_random {
                    ctx.write_str(" AUTO_RANDOM(");
                    ctx.write_str(&bits.to_string());
                    if let Some(range) = auto_random_range {
                        ctx.write_str(", ");
                        ctx.write_str(&range.to_string());
                    }
                    ctx.write_str(")");
                }
                position.restore(ctx)
            }
            AlterTableSpec::ModifyColumn {
                name,
                type_name,
                binary_literal_members: _,
                default,
                generated,
                auto_random,
                auto_random_range,
                not_null,
                charset,
                collate,
                comment,
                zerofill,
                binary_attr,
                position,
            } => {
                ctx.write_str("MODIFY COLUMN ");
                ctx.write_name(name);
                ctx.write_str(" ");
                ctx.write_str(type_name);
                if let Some(charset) = charset {
                    ctx.write_str(" CHARACTER SET ");
                    ctx.write_str(charset);
                }
                if let Some(collate) = collate {
                    ctx.write_str(" COLLATE ");
                    ctx.write_str(collate);
                }
                if *binary_attr {
                    ctx.write_str(" BINARY");
                }
                if *zerofill {
                    ctx.write_str(" ZEROFILL");
                }
                if let Some(default) = default {
                    ctx.write_str(" DEFAULT ");
                    default.restore(ctx);
                }
                if let Some(generated) = generated {
                    ctx.write_str(" GENERATED ALWAYS AS (");
                    ctx.write_str(&generated.expr);
                    ctx.write_str(") ");
                    ctx.write_str(if generated.stored {
                        "STORED"
                    } else {
                        "VIRTUAL"
                    });
                }
                match not_null {
                    Some(true) => ctx.write_str(" NOT NULL"),
                    Some(false) => ctx.write_str(" NULL"),
                    None => {}
                }
                if let Some(comment) = comment {
                    ctx.write_str(" COMMENT '");
                    ctx.write_str(&comment.replace('\'', "''"));
                    ctx.write_str("'");
                }
                if let Some(bits) = auto_random {
                    ctx.write_str(" AUTO_RANDOM(");
                    ctx.write_str(&bits.to_string());
                    if let Some(range) = auto_random_range {
                        ctx.write_str(", ");
                        ctx.write_str(&range.to_string());
                    }
                    ctx.write_str(")");
                }
                position.restore(ctx)
            }
            AlterTableSpec::AlterColumnDefault { name, default } => {
                ctx.write_str("ALTER COLUMN ");
                ctx.write_name(name);
                match default {
                    Some(default) => {
                        ctx.write_str(" SET DEFAULT ");
                        default.restore(ctx);
                    }
                    None => ctx.write_str(" DROP DEFAULT"),
                }
                Ok(())
            }
            AlterTableSpec::RenameColumn { old_name, new_name } => {
                ctx.write_str("RENAME COLUMN ");
                ctx.write_name(old_name);
                ctx.write_str(" TO ");
                ctx.write_name(new_name);
                Ok(())
            }
            AlterTableSpec::AddCheck {
                name,
                expr,
                enforced,
            } => {
                ctx.write_str("ADD ");
                if let Some(name) = name {
                    ctx.write_str("CONSTRAINT ");
                    ctx.write_name(name);
                    ctx.write_str(" ");
                }
                ctx.write_str("CHECK (");
                ctx.write_str(expr);
                ctx.write_str(")");
                if !enforced {
                    ctx.write_str(" NOT ENFORCED");
                }
                Ok(())
            }
            AlterTableSpec::AlterCheck { name, enforced } => {
                ctx.write_str("ALTER CONSTRAINT ");
                ctx.write_name(name);
                if *enforced {
                    ctx.write_str(" ENFORCED")
                } else {
                    ctx.write_str(" NOT ENFORCED")
                }
                Ok(())
            }
            AlterTableSpec::DropCheck { name } => {
                ctx.write_str("DROP CONSTRAINT ");
                ctx.write_name(name);
                Ok(())
            }
            AlterTableSpec::RenameTable { new_name } => {
                ctx.write_str("RENAME TO ");
                new_name.restore(ctx)
            }
            AlterTableSpec::RenameTables(pairs) => {
                ctx.write_str("RENAME TABLE ");
                for (i, (old, new)) in pairs.iter().enumerate() {
                    if i > 0 {
                        ctx.write_str(", ");
                    }
                    old.restore(ctx)?;
                    ctx.write_str(" TO ");
                    new.restore(ctx)?;
                }
                Ok(())
            }
            AlterTableSpec::AutoRandomBase(base) => {
                ctx.write_str("AUTO_RANDOM_BASE = ");
                ctx.write_str(&base.to_string());
                Ok(())
            }
            AlterTableSpec::RenameIndex { old_name, new_name } => {
                ctx.write_str("RENAME INDEX ");
                ctx.write_name(old_name);
                ctx.write_str(" TO ");
                ctx.write_name(new_name);
                Ok(())
            }
            AlterTableSpec::AlterIndexVisibility { name, invisible } => {
                ctx.write_str("ALTER INDEX ");
                ctx.write_name(name);
                ctx.write_str(if *invisible { " INVISIBLE" } else { " VISIBLE" });
                Ok(())
            }
            AlterTableSpec::Algorithm(name) => {
                ctx.write_str("ALGORITHM=");
                ctx.write_str(name);
                Ok(())
            }
            AlterTableSpec::Lock(name) => {
                ctx.write_str("LOCK=");
                ctx.write_str(name);
                Ok(())
            }
            AlterTableSpec::TableOption { name, value } => {
                ctx.write_str(name);
                ctx.write_str("=");
                ctx.write_str(value);
                Ok(())
            }
            AlterTableSpec::AddPartition { defs, count } => {
                if let Some(n) = count {
                    ctx.write_str("ADD PARTITION PARTITIONS ");
                    ctx.write_str(&n.to_string());
                    return Ok(());
                }
                ctx.write_str("ADD PARTITION (");
                for (i, def) in defs.iter().enumerate() {
                    if i > 0 {
                        ctx.write_str(", ");
                    }
                    ctx.write_str("PARTITION ");
                    ctx.write_name(&def.name);
                    if def.values_history {
                        ctx.write_str(" HISTORY");
                    } else if def.list_default && def.in_values.is_empty() {
                        ctx.write_str(" DEFAULT");
                    } else if !def.in_values.is_empty() {
                        ctx.write_str(" VALUES IN (");
                        write_list_in_values(ctx, &def.in_values);
                        ctx.write_str(")");
                    } else if !def.missing_bound {
                        ctx.write_str(" VALUES LESS THAN (");
                        match &def.less_than {
                            Some(v) => write_partition_bound(ctx, v),
                            None => ctx.write_str("MAXVALUE"),
                        }
                        for bound in &def.extra_bounds {
                            ctx.write_str(", ");
                            match bound {
                                Some(v) => write_partition_bound(ctx, v),
                                None => ctx.write_str("MAXVALUE"),
                            }
                        }
                        ctx.write_str(")");
                    }
                }
                ctx.write_str(")");
                Ok(())
            }
            AlterTableSpec::Repartition {
                option,
                update_indexes,
            } => {
                ctx.write_str("PARTITION BY ");
                option.restore(ctx)?;
                if !update_indexes.is_empty() {
                    ctx.write_str(" UPDATE INDEXES (");
                    for (i, update) in update_indexes.iter().enumerate() {
                        if i > 0 {
                            ctx.write_str(", ");
                        }
                        ctx.write_str(&update.name);
                        ctx.write_str(if update.global { " GLOBAL" } else { " LOCAL" });
                    }
                    ctx.write_str(")");
                }
                Ok(())
            }
            AlterTableSpec::DropPartition { if_exists, names } => {
                ctx.write_str("DROP PARTITION ");
                if *if_exists {
                    ctx.write_str("IF EXISTS ");
                }
                for (i, name) in names.iter().enumerate() {
                    if i > 0 {
                        ctx.write_str(", ");
                    }
                    ctx.write_name(name);
                }
                Ok(())
            }
            AlterTableSpec::TruncatePartition { names } => {
                ctx.write_str("TRUNCATE PARTITION ");
                for (i, name) in names.iter().enumerate() {
                    if i > 0 {
                        ctx.write_str(", ");
                    }
                    ctx.write_name(name);
                }
                Ok(())
            }
            AlterTableSpec::ExchangePartition { partition, table } => {
                ctx.write_str("EXCHANGE PARTITION ");
                ctx.write_name(partition);
                ctx.write_str(" WITH TABLE ");
                table.restore(ctx)
            }
            AlterTableSpec::SetTtl {
                expr,
                enable,
                job_interval,
            } => {
                if let Some(expr) = expr {
                    ctx.write_str("TTL = ");
                    ctx.write_str(expr);
                    if enable.is_some() || job_interval.is_some() {
                        ctx.write_str(" ");
                    }
                }
                if let Some(enable) = enable {
                    ctx.write_str("TTL_ENABLE = '");
                    ctx.write_str(if *enable { "ON" } else { "OFF" });
                    ctx.write_str("'");
                    if job_interval.is_some() {
                        ctx.write_str(" ");
                    }
                }
                if let Some(interval) = job_interval {
                    ctx.write_str("TTL_JOB_INTERVAL = '");
                    ctx.write_str(interval);
                    ctx.write_str("'");
                }
                Ok(())
            }
            AlterTableSpec::RemoveTtl => {
                ctx.write_str("REMOVE TTL");
                Ok(())
            }
            AlterTableSpec::SetAffinity(value) => {
                ctx.write_str("AFFINITY = '");
                ctx.write_str(value);
                ctx.write_str("'");
                Ok(())
            }
            AlterTableSpec::RemovePartitioning => {
                ctx.write_str("REMOVE PARTITIONING");
                Ok(())
            }
            AlterTableSpec::ReorganizePartition { names, defs } => {
                ctx.write_str("REORGANIZE PARTITION ");
                for (i, name) in names.iter().enumerate() {
                    if i > 0 {
                        ctx.write_str(", ");
                    }
                    ctx.write_name(name);
                }
                ctx.write_str(" INTO (");
                for (i, def) in defs.iter().enumerate() {
                    if i > 0 {
                        ctx.write_str(", ");
                    }
                    ctx.write_str("PARTITION ");
                    ctx.write_name(&def.name);
                    if def.list_default && def.in_values.is_empty() {
                        ctx.write_str(" DEFAULT");
                    } else if !def.in_values.is_empty() {
                        ctx.write_str(" VALUES IN (");
                        write_list_in_values(ctx, &def.in_values);
                        ctx.write_str(")");
                    } else if def.less_than.is_some() || !def.extra_bounds.is_empty() {
                        ctx.write_str(" VALUES LESS THAN (");
                        match &def.less_than {
                            Some(v) => write_partition_bound(ctx, v),
                            None => ctx.write_str("MAXVALUE"),
                        }
                        ctx.write_str(")");
                    }
                }
                ctx.write_str(")");
                Ok(())
            }
            AlterTableSpec::CoalescePartition(num) => {
                ctx.write_str("COALESCE PARTITION ");
                ctx.write_str(&num.to_string());
                Ok(())
            }
            AlterTableSpec::UnsupportedPartitionOp(msg) => {
                ctx.write_str("/* unsupported partition op: ");
                ctx.write_str(msg);
                ctx.write_str(" */");
                Ok(())
            }
            AlterTableSpec::Validation { with } => {
                ctx.write_str(if *with {
                    "WITH VALIDATION"
                } else {
                    "WITHOUT VALIDATION"
                });
                Ok(())
            }
            AlterTableSpec::OrderBy => {
                ctx.write_str("ORDER BY 1");
                Ok(())
            }
            AlterTableSpec::AnalyzePartition { names } => {
                ctx.write_str("ANALYZE PARTITION ");
                ctx.write_str(&names.join(", "));
                Ok(())
            }
            AlterTableSpec::FirstPartition { bound } => {
                ctx.write_str("FIRST PARTITION LESS THAN (");
                ctx.write_str(bound);
                ctx.write_str(")");
                Ok(())
            }
            AlterTableSpec::LastPartition { bound } => {
                ctx.write_str("LAST PARTITION LESS THAN (");
                ctx.write_str(bound);
                ctx.write_str(")");
                Ok(())
            }
            AlterTableSpec::AddForeignKey(fk) => {
                ctx.write_str("ADD ");
                if !fk.name.is_empty() {
                    ctx.write_str("CONSTRAINT ");
                    ctx.write_name(&fk.name);
                    ctx.write_str(" ");
                }
                ctx.write_str("FOREIGN KEY (");
                for (i, col) in fk.columns.iter().enumerate() {
                    if i > 0 {
                        ctx.write_str(", ");
                    }
                    ctx.write_name(col);
                }
                ctx.write_str(") REFERENCES ");
                if let Some(schema) = &fk.ref_schema {
                    ctx.write_name(schema);
                    ctx.write_str(".");
                }
                ctx.write_name(&fk.ref_table);
                if !fk.ref_columns.is_empty() {
                    ctx.write_str(" (");
                    for (i, col) in fk.ref_columns.iter().enumerate() {
                        if i > 0 {
                            ctx.write_str(", ");
                        }
                        ctx.write_name(col);
                    }
                    ctx.write_str(")");
                }
                if fk.on_update_cascade {
                    ctx.write_str(" ON UPDATE CASCADE");
                }
                if fk.on_update_set_null {
                    ctx.write_str(" ON UPDATE SET NULL");
                }
                if fk.on_update_set_default {
                    ctx.write_str(" ON UPDATE SET DEFAULT");
                }
                if fk.on_update_restrict {
                    ctx.write_str(" ON UPDATE RESTRICT");
                }
                if fk.on_delete_cascade {
                    ctx.write_str(" ON DELETE CASCADE");
                }
                if fk.on_delete_set_null {
                    ctx.write_str(" ON DELETE SET NULL");
                }
                if fk.on_delete_set_default {
                    ctx.write_str(" ON DELETE SET DEFAULT");
                }
                if fk.on_delete_restrict {
                    ctx.write_str(" ON DELETE RESTRICT");
                }
                Ok(())
            }
            AlterTableSpec::DropForeignKey { name } => {
                ctx.write_str("DROP FOREIGN KEY ");
                ctx.write_name(name);
                Ok(())
            }
            AlterTableSpec::Attributes {
                partition,
                attributes,
            } => {
                if let Some(partition) = partition {
                    ctx.write_str("PARTITION ");
                    ctx.write_name(partition);
                    ctx.write_str(" ");
                }
                ctx.write_str("ATTRIBUTES = ");
                match attributes {
                    Some(attributes) => {
                        ctx.write_str("'");
                        ctx.write_str(attributes);
                        ctx.write_str("'");
                    }
                    None => ctx.write_str("DEFAULT"),
                }
                Ok(())
            }
            AlterTableSpec::PartitionPlacementPolicy { partition, policy } => {
                ctx.write_str("PARTITION ");
                ctx.write_name(partition);
                ctx.write_str(" PLACEMENT POLICY = ");
                match policy {
                    Some(policy) => ctx.write_name(policy),
                    None => ctx.write_str("DEFAULT"),
                }
                Ok(())
            }
            AlterTableSpec::Cache { cached } => {
                ctx.write_str(if *cached { "CACHE" } else { "NOCACHE" });
                Ok(())
            }
            AlterTableSpec::TableComment(comment) => {
                ctx.write_str("COMMENT = '");
                ctx.write_str(&comment.replace('\'', "''"));
                ctx.write_str("'");
                Ok(())
            }
            AlterTableSpec::HypoTiFlashReplica(n) => {
                ctx.write_str("SET HYPO TIFLASH REPLICA ");
                ctx.write_str(&n.to_string());
                Ok(())
            }
            AlterTableSpec::ConvertCharset { charset, collate } => {
                ctx.write_str("CONVERT TO CHARACTER SET ");
                ctx.write_str(charset);
                if let Some(collate) = collate {
                    ctx.write_str(" COLLATE ");
                    ctx.write_str(collate);
                }
                Ok(())
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct AlterTableStmt {
    pub table: TableName,
    pub specs: Vec<AlterTableSpec>,
    /// True when the statement was written as `RENAME TABLE` (which lowers to
    /// a single `RENAME TO` spec). DDL error text distinguishes the two.
    pub from_rename_table: bool,
}

impl AlterTableStmt {
    pub fn restore(&self, ctx: &mut RestoreCtx) -> Result<()> {
        ctx.write_str("ALTER TABLE ");
        self.table.restore(ctx)?;
        ctx.write_str(" ");
        for (i, spec) in self.specs.iter().enumerate() {
            if i > 0 {
                ctx.write_str(", ");
            }
            spec.restore(ctx)?;
        }
        Ok(())
    }
}

/// RANGE bound text: integers stay bare, literal (string/temporal) bounds are
/// re-quoted the way TiDB prints them (`VALUES LESS THAN ("2020-01-01 00:00:00")`).
fn write_partition_bound(ctx: &mut RestoreCtx, bound: &str) {
    if bound.parse::<i64>().is_ok() || bound.parse::<f64>().is_ok() {
        ctx.write_str(bound);
    } else {
        ctx.write_str("\"");
        ctx.write_str(bound);
        ctx.write_str("\"");
    }
}

fn write_list_in_values(ctx: &mut RestoreCtx, entries: &[ListInEntry]) {
    for (j, entry) in entries.iter().enumerate() {
        if j > 0 {
            ctx.write_str(",");
        }
        match entry {
            ListInEntry::Default => ctx.write_str("DEFAULT"),
            ListInEntry::Row(row) => {
                let multi = row.len() > 1;
                if multi {
                    ctx.write_str("(");
                }
                for (k, lit) in row.iter().enumerate() {
                    if k > 0 {
                        ctx.write_str(",");
                    }
                    match lit {
                        ListLiteral::Null => ctx.write_str("NULL"),
                        ListLiteral::Number(n) => ctx.write_str(n),
                        ListLiteral::Expr(e) => ctx.write_str(e),
                        ListLiteral::String(s) => {
                            ctx.write_str("'");
                            ctx.write_str(&s.replace('\'', "''"));
                            ctx.write_str("'");
                        }
                    }
                }
                if multi {
                    ctx.write_str(")");
                }
            }
        }
    }
}
