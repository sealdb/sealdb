use super::column::ColumnInfo;
use super::index::{IndexColumn, IndexInfo};
use super::job::{STATE_PUBLIC, SchemaState};
use super::partition::PartitionInfo;
use sealdb_parser::model::CIStr;
use sealdb_types::{Datum, EvalType, FieldType};
use sealdb_util::collate::CollateMode;
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

pub const CURR_LATEST_TABLE_INFO_VERSION: u16 = 5;

/// TiDB `tidb_enable_clustered_index` (default `ON`). Decides, at CREATE TABLE
/// time, whether a PRIMARY KEY that names no `CLUSTERED` / `NONCLUSTERED`
/// keyword becomes the row handle:
/// * `ON` — every PRIMARY KEY is clustered (integer ones as `pk_is_handle`,
///   composite / string ones as a common handle).
/// * `INT_ONLY` — only single integer PRIMARY KEYs are clustered handles; other
///   PRIMARY KEYs stay secondary unique indexes.
/// * `OFF` — no PRIMARY KEY is clustered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClusteredIndexMode {
    #[default]
    On,
    IntOnly,
    Off,
}

impl ClusteredIndexMode {
    /// TiDB `GetClusteredIndexMode`-style parse of the variable literal.
    pub fn parse(value: &str) -> Option<Self> {
        match value
            .trim_matches(|c| c == '\'' || c == '"')
            .to_ascii_uppercase()
            .as_str()
        {
            "ON" | "1" | "TRUE" | "DEFAULT" => Some(Self::On),
            "INT_ONLY" => Some(Self::IntOnly),
            "OFF" | "0" | "FALSE" => Some(Self::Off),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::On => "ON",
            Self::IntOnly => "INT_ONLY",
            Self::Off => "OFF",
        }
    }

    /// Whether a single integer PRIMARY KEY becomes the integer row handle.
    pub fn clusters_int_primary(self) -> bool {
        matches!(self, Self::On | Self::IntOnly)
    }

    /// Whether a non-integer (composite / string) PRIMARY KEY becomes a common
    /// handle.
    pub fn clusters_common_primary(self) -> bool {
        matches!(self, Self::On)
    }
}

thread_local! {
    /// DDL runs on the session thread; the session installs its
    /// `tidb_enable_clustered_index` here for the duration of the statement so
    /// `BuildTableInfo` need not thread session state through the DDL layer.
    static CLUSTERED_INDEX_MODE: Cell<ClusteredIndexMode> =
        const { Cell::new(ClusteredIndexMode::On) };
    /// TiDB `sessionVars.IsExplicitlyNonClustered`: the session itself set
    /// `tidb_enable_clustered_index`.
    static CLUSTERED_INDEX_EXPLICIT: Cell<bool> = const { Cell::new(false) };
    /// TiDB `tidb_enable_check_constraint` (default ON): EXCHANGE PARTITION
    /// validates ENFORCED CHECK expressions when this is true.
    static ENABLE_CHECK_CONSTRAINT: Cell<bool> = const { Cell::new(true) };
}

pub fn clustered_index_mode() -> ClusteredIndexMode {
    CLUSTERED_INDEX_MODE.with(|mode| mode.get())
}

/// Runs `f` with `tidb_enable_clustered_index` overridden, restoring the
/// previous value afterwards.
pub fn with_clustered_index_mode<T>(mode: ClusteredIndexMode, f: impl FnOnce() -> T) -> T {
    let previous = CLUSTERED_INDEX_MODE.with(|cell| cell.replace(mode));
    let out = f();
    CLUSTERED_INDEX_MODE.with(|cell| cell.set(previous));
    out
}

/// Runs `f` with the "session explicitly set the clustered-index mode" flag
/// overridden, restoring the previous value afterwards.
pub fn with_clustered_index_explicit<T>(explicit: bool, f: impl FnOnce() -> T) -> T {
    let previous = CLUSTERED_INDEX_EXPLICIT.with(|cell| cell.replace(explicit));
    let out = f();
    CLUSTERED_INDEX_EXPLICIT.with(|cell| cell.set(previous));
    out
}

/// Whether the session explicitly set `tidb_enable_clustered_index`.
pub fn clustered_index_explicit() -> bool {
    CLUSTERED_INDEX_EXPLICIT.with(Cell::get)
}

pub fn enable_check_constraint() -> bool {
    ENABLE_CHECK_CONSTRAINT.with(|c| c.get())
}

pub fn with_enable_check_constraint<T>(on: bool, f: impl FnOnce() -> T) -> T {
    let previous = ENABLE_CHECK_CONSTRAINT.with(|cell| cell.replace(on));
    let out = f();
    ENABLE_CHECK_CONSTRAINT.with(|cell| cell.set(previous));
    out
}

/// TiDB global `tidb_enable_foreign_key` (default ON). Foreign keys created
/// while it is OFF are persisted as invalid and rendered with `/* FOREIGN KEY
/// INVALID */` by SHOW CREATE TABLE.
static FOREIGN_KEY_ENABLED: AtomicBool = AtomicBool::new(true);

pub fn foreign_key_enabled() -> bool {
    FOREIGN_KEY_ENABLED.load(Ordering::Relaxed)
}

pub fn set_foreign_key_enabled(on: bool) {
    FOREIGN_KEY_ENABLED.store(on, Ordering::Relaxed);
}

/// TiDB `model.SequenceInfo`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SequenceInfo {
    pub start: i64,
    pub cache: bool,
    pub cycle: bool,
    pub min_value: i64,
    pub max_value: i64,
    pub increment: i64,
    pub cache_value: i64,
    #[serde(default)]
    pub comment: String,
    /// Next value to return from NEXTVAL (base + offset style).
    #[serde(default)]
    pub next_value: i64,
}

impl Default for SequenceInfo {
    fn default() -> Self {
        Self {
            start: 1,
            cache: true,
            cycle: false,
            min_value: 1,
            max_value: 9223372036854775806,
            increment: 1,
            cache_value: 1000,
            comment: String::new(),
            next_value: 1,
        }
    }
}

impl SequenceInfo {
    pub fn with_defaults_for_increment(increment: i64) -> Self {
        let increment = if increment == 0 { 1 } else { increment };
        let (start, min_value, max_value) = if increment > 0 {
            (1, 1, 9223372036854775806)
        } else {
            (-1, -9223372036854775807, -1)
        };
        Self {
            start,
            min_value,
            max_value,
            increment,
            next_value: start,
            ..Self::default()
        }
    }

    /// Allocate and return the next sequence value.
    pub fn next_val(&mut self) -> Result<i64, String> {
        let cur = self.next_value;
        if self.increment > 0 {
            if cur > self.max_value {
                if self.cycle {
                    self.next_value = self.min_value;
                    let out = self.next_value;
                    self.next_value = self.next_value.saturating_add(self.increment);
                    return Ok(out);
                }
                return Err("Sequence has run out".to_string());
            }
        } else if cur < self.min_value {
            if self.cycle {
                self.next_value = self.max_value;
                let out = self.next_value;
                self.next_value = self.next_value.saturating_add(self.increment);
                return Ok(out);
            }
            return Err("Sequence has run out".to_string());
        }
        self.next_value = cur.saturating_add(self.increment);
        Ok(cur)
    }
}

/// TiDB `model.ViewInfo` — metadata for a VIEW (select text + security attrs).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ViewInfo {
    #[serde(default = "default_view_algorithm")]
    pub algorithm: String,
    #[serde(default)]
    pub definer: String,
    #[serde(default = "default_view_security")]
    pub security: String,
    pub select_stmt: String,
    #[serde(default = "default_view_check_option")]
    pub check_option: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cols: Vec<CIStr>,
}

fn default_view_algorithm() -> String {
    "UNDEFINED".to_string()
}

fn default_view_security() -> String {
    "DEFINER".to_string()
}

fn default_view_check_option() -> String {
    "NONE".to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TableInfo {
    pub id: i64,
    pub name: CIStr,
    pub charset: String,
    pub collate: String,
    #[serde(rename = "cols")]
    pub columns: Vec<ColumnInfo>,
    #[serde(rename = "index_info", default, skip_serializing_if = "Vec::is_empty")]
    pub indices: Vec<IndexInfo>,
    /// TiDB `TableInfo.ForeignKeys`: `FOREIGN KEY` constraints in definition
    /// order. The matching local index is created automatically at DDL time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub foreign_keys: Vec<ForeignKeyInfo>,
    pub state: SchemaState,
    pub pk_is_handle: bool,
    /// Clustered PRIMARY KEY that is not a single integer column: the handle is
    /// the encoded PK prefix (TiDB `TableInfo.CommonHandle`). Secondary index
    /// keys then carry the PK columns, so they cover them.
    #[serde(default)]
    pub common_handle: bool,
    #[serde(default)]
    pub version: u16,
    #[serde(default)]
    pub max_col_id: i64,
    #[serde(default)]
    pub max_idx_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition: Option<PartitionInfo>,
    /// TiDB TTL table option (SHOW CREATE /*T![ttl] … */).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<TtlInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<ViewInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence: Option<SequenceInfo>,
    /// TiDB placement attributes (`ALTER TABLE … ATTRIBUTES`), surfaced through
    /// `information_schema.attributes`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attributes: Vec<(String, String)>,
    /// TiDB `SHARD_ROW_ID_BITS`: how many high bits of a heap table's
    /// `_tidb_rowid` are randomized per allocation batch.
    #[serde(default)]
    pub shard_row_id_bits: u8,
    /// TiDB `PRE_SPLIT_REGIONS` (echoed by SHOW CREATE TABLE).
    #[serde(default)]
    pub pre_split_regions: u8,
    /// TiDB `AUTO_ID_CACHE`: how many auto ids are reserved per allocation
    /// batch (SHOW CREATE echoes `/*T![auto_id_cache] AUTO_ID_CACHE=n */`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_id_cache: Option<i64>,
    /// TiDB `TableInfo.AutoIncID` from the `AUTO_INCREMENT = n` table option:
    /// the first id a fresh table hands out. Restored on `ON COMMIT DELETE
    /// ROWS` reset and reported by `SHOW CREATE TABLE`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_increment: Option<i64>,
    /// TiDB cached-table flag (`ALTER TABLE … CACHE`): the table is held in
    /// memory by TiKV. `SHOW CREATE TABLE` echoes `/* CACHED ON */`, and most
    /// DDL (and any DDL on a partitioned table) is refused with 8242.
    #[serde(default)]
    pub cached_table: bool,
    /// TiDB `AUTO_RANDOM_BASE` / `_tidb_rowid` shard seed, unused here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_random_base: Option<i64>,
    /// TiDB `AFFINITY` table option: `"table"` or `"partition"` when set,
    /// empty when unset (`AFFINITY='none'` / `AFFINITY=''`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub affinity: String,
    /// Session-local `CREATE TEMPORARY TABLE` (never persisted): SHOW CREATE
    /// prints `CREATE TEMPORARY TABLE`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub temporary: bool,
    /// TiDB global temporary table (`CREATE GLOBAL TEMPORARY TABLE … ON COMMIT
    /// DELETE ROWS`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub on_commit_delete_rows: bool,
    /// Column / table `CHECK (expr) [NOT] ENFORCED` constraints (TiDB).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<CheckConstraint>,
    /// TiDB `PLACEMENT POLICY='name'` table option.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement_policy: Option<String>,
    /// TiDB `TableInfo.Comment`: the `COMMENT='…'` table option, echoed by
    /// `SHOW CREATE TABLE` and `information_schema.tables.TABLE_COMMENT`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
    /// TiDB hypothetical TiFlash replica count (`SET HYPO TIFLASH REPLICA n`).
    #[serde(default)]
    pub hypo_tiflash_replica: u8,
}

/// One `CHECK` constraint captured at CREATE TABLE time.
#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub struct CheckConstraint {
    /// Constraint name (`t_chk_1` when the DDL omitted one). Unique per table,
    /// case-insensitively.
    pub name: String,
    /// Constraint expression in TiDB's stored text form (back-quoted column
    /// names, lowercased functions, `_utf8mb4` string introducers).
    pub expr: String,
    pub enforced: bool,
    /// Column the CHECK was declared on, for a column-level constraint. Such a
    /// constraint is dropped together with its column; a table-level one that
    /// references the column refuses the drop (3959).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Persisted TTL metadata (TiDB `TTLInfo`).
#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub struct TtlInfo {
    pub expr: String,
    pub enable: bool,
    pub job_interval: String,
}

/// `FOREIGN KEY` constraint metadata (TiDB `FKInfo`).
///
/// Only CASCADE is distinguished from the RESTRICT-like default: that is the
/// distinction TiDB's `Foreign_Key_Check` / `Foreign_Key_Cascade` planning
/// (and therefore EXPLAIN) makes.
#[derive(Clone, Debug, Default, Serialize, Deserialize, Eq, PartialEq)]
pub struct ForeignKeyInfo {
    /// Constraint name (`fk_1`); MySQL generates `<table>_ibfk_<n>` when the
    /// DDL omits it.
    pub name: String,
    /// Local columns, in declaration order.
    pub cols: Vec<String>,
    /// Referenced table, unqualified.
    pub ref_table: String,
    /// Referenced database when the DDL spelled out `REFERENCES db.t`
    /// (TiDB allows cross-schema foreign keys); `None` means the child
    /// table's own schema.
    #[serde(default)]
    pub ref_schema: Option<String>,
    /// Referenced columns; empty means the referenced table's PRIMARY KEY.
    pub ref_cols: Vec<String>,
    #[serde(default)]
    pub on_update_cascade: bool,
    #[serde(default)]
    pub on_delete_cascade: bool,
    #[serde(default)]
    pub on_update_set_null: bool,
    #[serde(default)]
    pub on_update_restrict: bool,
    #[serde(default)]
    pub on_delete_set_null: bool,
    #[serde(default)]
    pub on_delete_restrict: bool,
    /// Created while `tidb_enable_foreign_key` was OFF; rendered with the
    /// `/* FOREIGN KEY INVALID */` marker and not enforced.
    #[serde(default)]
    pub invalid: bool,
}

impl TableInfo {
    pub fn new(id: i64, name: impl Into<String>, columns: Vec<ColumnInfo>) -> Self {
        let max_col_id = columns.iter().map(|c| c.id).max().unwrap_or(0);
        Self {
            id,
            name: CIStr::new(name),
            charset: "utf8mb4".to_string(),
            collate: "utf8mb4_bin".to_string(),
            columns,
            indices: Vec::new(),
            foreign_keys: Vec::new(),
            state: STATE_PUBLIC,
            pk_is_handle: false,
            common_handle: false,
            version: CURR_LATEST_TABLE_INFO_VERSION,
            max_col_id,
            max_idx_id: 0,
            partition: None,
            ttl: None,
            view: None,
            sequence: None,
            attributes: Vec::new(),
            shard_row_id_bits: 0,
            pre_split_regions: 0,
            auto_id_cache: None,
            auto_increment: None,
            cached_table: false,
            auto_random_base: None,
            affinity: String::new(),
            temporary: false,
            on_commit_delete_rows: false,
            checks: Vec::new(),
            placement_policy: None,
            comment: String::new(),
            hypo_tiflash_replica: 0,
        }
    }

    /// True when the table carries an `AFFINITY` option (partition affinity
    /// tables refuse partition maintenance DDL).
    pub fn has_affinity(&self) -> bool {
        !self.affinity.is_empty()
    }

    /// Clustered PRIMARY KEY: integer handle or common handle.
    pub fn pk_is_clustered(&self) -> bool {
        self.pk_is_handle || self.common_handle
    }

    /// Leading column of a clustered PRIMARY KEY (the seek prefix of a
    /// `TableRangeScan` on a common handle).
    pub fn clustered_prefix_column(&self) -> Option<&ColumnInfo> {
        if !self.pk_is_clustered() {
            return None;
        }
        let pk = self.indices.iter().find(|idx| idx.primary)?;
        let first = pk.columns.first()?;
        self.columns
            .iter()
            .find(|col| col.name.l() == first.name.l())
    }

    pub fn is_view(&self) -> bool {
        self.view.is_some()
    }

    pub fn is_sequence(&self) -> bool {
        self.sequence.is_some()
    }

    pub fn find_index_covering(&self, column: &str) -> Option<&IndexInfo> {
        let name = column.to_ascii_lowercase();
        self.indices.iter().find(|idx| {
            // Clustered integer PRIMARY KEY is the row handle, not an index path.
            !(idx.primary && self.pk_is_handle)
                && !idx.invisible
                && idx.columns.first().is_some_and(|col| col.name.l() == name)
        })
    }

    /// Unique index whose only column is `column` — the point-get access path
    /// TiDB prefers over a composite index sharing that leading column.
    pub fn find_unique_index_on(&self, column: &str) -> Option<&IndexInfo> {
        let name = column.to_ascii_lowercase();
        self.indices.iter().find(|idx| {
            !(idx.primary && self.pk_is_handle)
                && !idx.invisible
                && idx.unique
                && idx.columns.len() == 1
                && idx.columns[0].name.l() == name
        })
    }

    /// `(col_id, FieldType)` pairs for v128 row decode (no type tags in the data).
    pub fn col_field_types(&self) -> Vec<(i64, FieldType)> {
        self.columns
            .iter()
            .map(|c| (c.id, c.field_type.clone()))
            .collect()
    }

    /// Collation sort-key mode of each index column, positionally. `None`
    /// means "keep raw bytes" (non-string or `binary` charset). TiDB encodes
    /// `collator.Key` into index keys so equal-under-collation values (`'a'`
    /// and `'A'` under `utf8mb4_general_ci`) share one entry.
    pub fn index_collations(&self, index: &IndexInfo) -> Vec<Option<CollateMode>> {
        index
            .columns
            .iter()
            .map(|col| {
                let table_col = self.columns.get(col.offset as usize)?;
                let ft = &table_col.field_type;
                // Only the string family is encoded through the collator:
                // `ENUM`/`SET` index values are stored as their numeric code and
                // keep the raw bytes (TiDB `types.IsString`: char/blob/varchar).
                if !matches!(
                    ft.tp,
                    sealdb_types::field_type::TYPE_STRING
                        | sealdb_types::field_type::TYPE_VAR_STRING
                        | sealdb_types::field_type::TYPE_VARCHAR
                        | sealdb_types::field_type::TYPE_BLOB
                        | sealdb_types::field_type::TYPE_TINY_BLOB
                        | sealdb_types::field_type::TYPE_MEDIUM_BLOB
                        | sealdb_types::field_type::TYPE_LONG_BLOB
                ) {
                    return None;
                }
                if ft.charset == "binary" || ft.collate == "binary" || ft.collate.is_empty() {
                    return None;
                }
                let mode = CollateMode::from_name(&ft.collate);
                (mode != CollateMode::Bin).then_some(mode)
            })
            .collect()
    }

    /// Whether any index column stores a key that cannot be turned back into the
    /// column text (TiDB keeps a "restored data" copy in the index value and
    /// still reads the index alone; SealDB does not store that copy yet, so the
    /// covering read falls back to a table fetch).
    ///
    /// Only a mode that rewrites the bytes counts: `bin` keeps them verbatim,
    /// while the legacy `*_bin` (PAD SPACE) collations drop trailing spaces,
    /// `*_ci` / the UCA weight path replace the value with a sort key, and
    /// `gbk_bin` re-encodes UTF-8 as GBK.
    pub fn index_has_collation_key(&self, index: &IndexInfo) -> bool {
        self.index_collations(index).iter().any(Option::is_some)
    }

    /// Integer clustered PRIMARY KEY column (`pk_is_handle`). Prefer the
    /// PRIMARY KEY index column; fall back to first INT for legacy tables.
    pub fn handle_column(&self) -> Option<&ColumnInfo> {
        if self.pk_is_handle
            && let Some(pk) = self.indices.iter().find(|idx| idx.primary)
            && let Some(col) = pk.columns.first()
        {
            return self
                .columns
                .iter()
                .find(|c| c.offset == col.offset)
                .filter(|c| c.field_type.eval_type() == EvalType::Int);
        }
        self.columns
            .iter()
            .find(|col| col.id == 1 && col.field_type.eval_type() == EvalType::Int)
    }

    /// Cut one index part to its declared prefix length (`CutDatumByPrefixLen`).
    fn truncate_index_part(&self, part: &IndexColumn, value: Datum) -> Datum {
        if part.length < 0 {
            return value;
        }
        let bytes = match &value {
            Datum::Bytes(bytes) | Datum::Bit(bytes) => bytes,
            _ => return value,
        };
        let field_type = self
            .columns
            .get(part.offset as usize)
            .map(|column| column.field_type.clone())
            .unwrap_or_default();
        let byte_counted = field_type.charset.eq_ignore_ascii_case("binary")
            || field_type.charset.eq_ignore_ascii_case("ascii");
        let length = part.length as usize;
        let truncated = if byte_counted {
            if bytes.len() <= length {
                None
            } else {
                Some(bytes[..length].to_vec())
            }
        } else {
            let Ok(text) = std::str::from_utf8(bytes) else {
                return value;
            };
            if text.chars().count() <= length {
                None
            } else {
                Some(text.chars().take(length).collect::<String>().into_bytes())
            }
        };
        match (truncated, value) {
            (None, value) => value,
            (Some(bytes), Datum::Bit(_)) => Datum::Bit(bytes),
            (Some(bytes), _) => Datum::Bytes(bytes),
        }
    }

    /// Prefix-truncate the index values already supplied, without padding the
    /// missing trailing index columns. Range bounds only cover a prefix of the
    /// index columns, so padding them with NULL would encode past the key.
    pub fn index_prefix_values(&self, index: &IndexInfo, values: &[Datum]) -> Vec<Datum> {
        values
            .iter()
            .enumerate()
            .map(|(pos, value)| match index.columns.get(pos) {
                Some(part) => self.truncate_index_part(part, value.clone()),
                None => value.clone(),
            })
            .collect()
    }

    /// Values stored in an index key for `values` (already in index-column
    /// order): string parts of a prefix index are cut to their declared prefix
    /// length (`CutDatumByPrefixLen`), matching TiDB's key encoding. The full
    /// value remains in the table row and is restored by the lookup probe.
    pub fn index_key_values(&self, index: &IndexInfo, values: &[Datum]) -> Vec<Datum> {
        index
            .columns
            .iter()
            .enumerate()
            .map(|(pos, part)| {
                let value = values.get(pos).cloned().unwrap_or(Datum::Null);
                self.truncate_index_part(part, value)
            })
            .collect()
    }

    /// TiDB `isIndexColsCoveringCol`: a prefix key part as long as the column
    /// itself (`c0(255)` on TINYTEXT) holds the whole value.
    pub fn index_part_is_full(&self, part: &IndexColumn) -> bool {
        part.length < 0
            || self
                .columns
                .iter()
                .find(|col| col.name.o().eq_ignore_ascii_case(part.name.o()))
                .is_some_and(|col| {
                    use sealdb_types::field_type::{
                        TYPE_BLOB, TYPE_LONG_BLOB, TYPE_MEDIUM_BLOB, TYPE_TINY_BLOB,
                    };
                    let ft = &col.field_type;
                    // TiDB `SetDefaultFlen` sizes TEXT/BLOB from the storage
                    // class when the definition leaves the length open.
                    let flen = match ft.tp {
                        _ if ft.flen >= 0 => ft.flen as i64,
                        TYPE_TINY_BLOB => 255,
                        TYPE_BLOB => 65_535,
                        TYPE_MEDIUM_BLOB => 16_777_215,
                        TYPE_LONG_BLOB => 4_294_967_295,
                        _ => return false,
                    };
                    part.length as i64 == flen
                })
    }

    pub fn covering_column_names(&self, index: &IndexInfo) -> Vec<String> {
        // A prefix key part (`name(2)`) stores only its leading characters, so
        // it cannot answer a read of the whole column; TiDB keeps a table
        // lookup for those (`IndexLookUp`).
        let mut names: Vec<String> = index
            .columns
            .iter()
            .filter(|col| col.length < 0 || self.index_part_is_full(col))
            .map(|col| col.name.o().to_string())
            .collect();
        // Only an integer PRIMARY KEY handle is free with the index key.
        // Non-PK tables use `_tidb_rowid`; first INT is not covered by a
        // secondary index (`KEY (b)` + `SELECT *` → IndexLookUp, not IndexReader).
        if self.pk_is_handle
            && let Some(handle) = self.handle_column()
        {
            let handle_name = handle.name.o();
            if !names
                .iter()
                .any(|name| name.eq_ignore_ascii_case(handle_name))
            {
                names.push(handle_name.to_string());
            }
        }
        // A common handle is encoded into every secondary index key, so the PK
        // columns are covered (`KEY idx_9(col_11)` covers `col_14` when the
        // clustered PK starts with `col_14`).
        if self.common_handle
            && let Some(pk) = self.indices.iter().find(|idx| idx.primary)
        {
            for col in &pk.columns {
                let name = col.name.o();
                if !names.iter().any(|have| have.eq_ignore_ascii_case(name)) {
                    names.push(name.to_string());
                }
            }
        }
        names
    }

    pub fn index_covers(&self, index: &IndexInfo, columns: &[String]) -> bool {
        let available = self.covering_column_names(index);
        columns.iter().all(|needed| {
            available
                .iter()
                .any(|have| have.eq_ignore_ascii_case(needed))
        })
    }
}
