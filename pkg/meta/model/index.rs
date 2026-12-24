use super::job::{STATE_PUBLIC, SchemaState};
use sealdb_parser::model::CIStr;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IndexColumn {
    pub name: CIStr,
    pub offset: i32,
    /// UnspecifiedLength (-1) when the full column is indexed.
    /// Prefix indexes stay out of .
    #[serde(default = "unspecified_length")]
    pub length: i32,
}

fn unspecified_length() -> i32 {
    -1
}

impl IndexColumn {
    pub fn new(name: impl Into<String>, offset: i32) -> Self {
        Self {
            name: CIStr::new(name),
            offset,
            length: -1,
        }
    }
}

/// TiDB `model.IndexInfo` core fields used by .
/// Completeness wave / not this feature: invisible, global, MV, vector,
/// partial. ADD INDEX walks SchemaState via ddl/reorg.rs.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IndexInfo {
    pub id: i64,
    #[serde(rename = "idx_name")]
    pub name: CIStr,
    #[serde(rename = "tbl_name")]
    pub table: CIStr,
    #[serde(rename = "idx_cols")]
    pub columns: Vec<IndexColumn>,
    pub state: SchemaState,
    #[serde(rename = "is_unique", default)]
    pub unique: bool,
    #[serde(rename = "is_primary", default)]
    pub primary: bool,
    /// TiDB `GLOBAL` index: spans every partition of a partitioned table.
    #[serde(default)]
    pub global: bool,
    /// TiDB `INVISIBLE` index: hidden from the optimizer (ALTER INDEX).
    #[serde(default)]
    pub invisible: bool,
    /// TiDB partial index predicate: only rows satisfying it take a key entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub where_clause: Option<String>,
    /// TiDB `INDEX … COMMENT '<text>'` (surfaced by
    /// `information_schema.statistics.INDEX_COMMENT` and `SHOW CREATE TABLE`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
    /// TiDB hypothetical index (`CREATE INDEX … TYPE HYPO`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hypo: bool,
}

impl IndexInfo {
    pub fn new(
        id: i64,
        name: impl Into<String>,
        table: impl Into<String>,
        columns: Vec<IndexColumn>,
    ) -> Self {
        Self {
            id,
            name: CIStr::new(name),
            table: CIStr::new(table),
            columns,
            state: STATE_PUBLIC,
            unique: false,
            primary: false,
            global: false,
            invisible: false,
            where_clause: None,
            comment: String::new(),
            hypo: false,
        }
    }

    pub fn with_flags(mut self, unique: bool, primary: bool) -> Self {
        self.unique = unique || primary;
        self.primary = primary;
        self
    }

    /// TiDB `INDEX … GLOBAL` option.
    pub fn with_global(mut self, global: bool) -> Self {
        self.global = global;
        self
    }

    /// TiDB `INDEX … INVISIBLE` option.
    pub fn with_invisible(mut self, invisible: bool) -> Self {
        self.invisible = invisible;
        self
    }

    /// TiDB partial index predicate (`UNIQUE KEY idx (c) WHERE <expr>`).
    pub fn with_where_clause(mut self, where_clause: Option<String>) -> Self {
        self.where_clause = where_clause;
        self
    }

    /// TiDB `INDEX … COMMENT '<text>'` option.
    pub fn with_comment(mut self, comment: Option<String>) -> Self {
        self.comment = comment.unwrap_or_default();
        self
    }

    /// TiDB hypothetical index option.
    pub fn with_hypo(mut self, hypo: bool) -> Self {
        self.hypo = hypo;
        self
    }
}

type HypoIndexRegistry = HashMap<(String, String), HashMap<String, IndexInfo>>;

fn hypo_index_registry() -> &'static Mutex<HypoIndexRegistry> {
    static REGISTRY: OnceLock<Mutex<HypoIndexRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// TiDB keeps hypothetical indexes in session variables keyed by schema/table
/// name, not in the table metadata, so they survive `DROP TABLE` followed by a
/// `CREATE TABLE` with the same name.
pub fn remember_hypo_index(schema: &str, table: &str, index: &IndexInfo) {
    if let Ok(mut map) = hypo_index_registry().lock() {
        map.entry((schema.to_lowercase(), table.to_lowercase()))
            .or_default()
            .insert(index.name.o().to_lowercase(), index.clone());
    }
}

pub fn forget_hypo_index(schema: &str, table: &str, index: &str) {
    if let Ok(mut map) = hypo_index_registry().lock() {
        if let Some(entry) = map.get_mut(&(schema.to_lowercase(), table.to_lowercase())) {
            entry.remove(&index.to_lowercase());
        }
    }
}

pub fn registered_hypo_indexes(schema: &str, table: &str) -> Vec<IndexInfo> {
    hypo_index_registry()
        .lock()
        .ok()
        .and_then(|map| {
            map.get(&(schema.to_lowercase(), table.to_lowercase()))
                .map(|entry| entry.values().cloned().collect())
        })
        .unwrap_or_default()
}
