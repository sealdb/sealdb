/// In-memory stats Handle (TiDB `statistics/handle`).
///
/// Statistics persist under one Storage key per table (`mtabstats:<db>\0<table>`,
/// mirroring TiDB's per-table `mysql.stats_meta` / `mysql.stats_histograms`
/// rows) and only dirty tables are written on [`Handle::drain_changes`]. The
/// legacy whole-snapshot key stays as a read-once migration source.
use crate::table::{
    ColumnStats, Histogram, HistogramBucket, IndexBucket, IndexHistogram, IndexStats,
    PartitionStats, Table, TopN,
};
use sealdb_errno::{ERR_UNKNOWN_ERROR, Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

/// Legacy whole-snapshot stats key (read-only migration source).
pub const STATS_STORAGE_KEY: &[u8] = b"mstats";
/// Prefix of per-table stats keys: `mtabstats:<db>\0<table>`.
pub const STATS_TABLE_KEY_PREFIX: &[u8] = b"mtabstats:";

/// Storage key of one table's statistics snapshot (lowercase db/table).
pub fn stats_table_key(db: &str, table: &str) -> Vec<u8> {
    let mut key = STATS_TABLE_KEY_PREFIX.to_vec();
    key.extend_from_slice(db.to_ascii_lowercase().as_bytes());
    key.push(0);
    key.extend_from_slice(table.to_ascii_lowercase().as_bytes());
    key
}

/// End bound for scans over [`STATS_TABLE_KEY_PREFIX`] (exclusive).
pub fn stats_table_scan_end() -> Vec<u8> {
    let mut end = STATS_TABLE_KEY_PREFIX.to_vec();
    if let Some(last) = end.last_mut() {
        *last = last.saturating_add(1);
    }
    end
}

/// One incremental persistence operation: `(storage_key, Some(payload))` to
/// write a table or `(storage_key, None)` to delete its key.
pub type StatsPersistOp = (Vec<u8>, Option<Vec<u8>>);

/// Tables changed since the last persistence drain.
#[derive(Default)]
struct StatsChanges {
    dirty: HashSet<(String, String)>,
    removed: HashSet<(String, String)>,
}

/// One registered extended statistics object (TiDB `mysql.stats_extended`).
#[derive(Clone, Debug)]
pub struct ExtendedStats {
    pub name: String,
    /// TiDB `StatsTypeCorrelation`; only that kind is accepted at DDL time.
    pub kind: String,
    pub columns: Vec<String>,
    /// Collected correlation value (None until a successful `ANALYZE`).
    pub stats: Option<f64>,
    /// TiDB `mysql.stats_extended.status`: 0 created / not yet analyzed, 1
    /// analyzed and active.
    pub status: i64,
}

pub struct Handle {
    inner: Mutex<HashMap<(String, String), Table>>,
    /// Soft-deleted stats (TiDB `DROP STATS`): `mysql.stats_meta` /
    /// `stats_histograms` keep their rows with zeroed counters while the
    /// buckets and TopN are gone. The planner never sees these entries.
    dropped: Mutex<HashMap<(String, String), Table>>,
    /// Locked table / partition ids (TiDB `mysql.stats_table_locked`): `LOCK
    /// STATS` rows, surfaced through `mysql.stats_table_locked` and
    /// `SHOW STATS_LOCKED`. Explicit/auto `ANALYZE` does not consult the set
    /// yet (see the `statistics/lock_table_stats` entry in progress.md).
    locked: Mutex<HashSet<i64>>,
    /// Extended statistics per table id (TiDB `mysql.stats_extended`), in
    /// creation order so duplicate-column-set checks match TiDB.
    extended: Mutex<HashMap<i64, Vec<ExtendedStats>>>,
    /// `mysql.stats_fm_sketch` rows as `(table_id, partition_id, hist_id)`.
    fm_sketches: Mutex<HashSet<(i64, i64, i64)>>,
    /// Per-table persistence queue (written incrementally, see `drain_changes`).
    changes: Mutex<StatsChanges>,
}

impl Handle {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            dropped: Mutex::new(HashMap::new()),
            locked: Mutex::new(HashSet::new()),
            extended: Mutex::new(HashMap::new()),
            fm_sketches: Mutex::new(HashSet::new()),
            changes: Mutex::new(StatsChanges::default()),
        }
    }

    /// Extended statistics registered on `table_id`, in creation order.
    pub fn extended_stats(&self, table_id: i64) -> Vec<ExtendedStats> {
        self.extended
            .lock()
            .expect("stats lock")
            .get(&table_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Register one extended statistics object (the caller validated names,
    /// duplicate columns and column-set uniqueness).
    pub fn add_extended_stats(&self, table_id: i64, stats: ExtendedStats) {
        self.extended
            .lock()
            .expect("stats lock")
            .entry(table_id)
            .or_default()
            .push(stats);
    }

    /// Record the correlation value produced by `ANALYZE` for the named
    /// extended statistics object.
    pub fn set_extended_stats_value(
        &self,
        table_id: i64,
        name: &str,
        stats: Option<f64>,
        status: i64,
    ) {
        let mut extended = self.extended.lock().expect("stats lock");
        if let Some(items) = extended.get_mut(&table_id)
            && let Some(item) = items.iter_mut().find(|s| s.name.eq_ignore_ascii_case(name))
        {
            item.stats = stats;
            item.status = status;
        }
    }

    /// Every extended statistics row `(table_id, stats)` in creation order.
    pub fn all_extended_stats(&self) -> Vec<(i64, ExtendedStats)> {
        let extended = self.extended.lock().expect("stats lock");
        let mut ids: Vec<i64> = extended.keys().copied().collect();
        ids.sort_unstable();
        ids.into_iter()
            .flat_map(|id| {
                extended
                    .get(&id)
                    .into_iter()
                    .flatten()
                    .cloned()
                    .map(move |stats| (id, stats))
            })
            .collect()
    }

    /// Drop the extended statistics called `name`; returns whether a row was
    /// removed.
    pub fn drop_extended_stats(&self, table_id: i64, name: &str) -> bool {
        let mut extended = self.extended.lock().expect("stats lock");
        let Some(stats) = extended.get_mut(&table_id) else {
            return false;
        };
        let before = stats.len();
        stats.retain(|s| !s.name.eq_ignore_ascii_case(name));
        before != stats.len()
    }

    /// Record the FM sketch rows an `ANALYZE` produced. TiDB keys them by
    /// table, partition and histogram id, so re-analyzing the same table keeps
    /// the row count stable.
    pub fn record_fm_sketches(&self, rows: impl IntoIterator<Item = (i64, i64, i64)>) {
        let mut fm = self.fm_sketches.lock().expect("stats lock");
        for row in rows {
            fm.insert(row);
        }
    }

    /// `TRUNCATE TABLE mysql.stats_fm_sketch`.
    pub fn clear_fm_sketches(&self) {
        self.fm_sketches.lock().expect("stats lock").clear();
    }

    /// `mysql.stats_fm_sketch` rows in a stable order.
    pub fn fm_sketch_ids(&self) -> Vec<(i64, i64, i64)> {
        let mut rows: Vec<(i64, i64, i64)> = self
            .fm_sketches
            .lock()
            .expect("stats lock")
            .iter()
            .copied()
            .collect();
        rows.sort_unstable();
        rows
    }

    /// Lock statistics collection for `ids`; returns the ids that were already
    /// locked (TiDB `AddLockedTables` skipped list).
    pub fn lock_stats(&self, ids: &[i64]) -> Vec<i64> {
        let mut locked = self.locked.lock().expect("stats lock");
        let mut skipped = Vec::new();
        for id in ids {
            if !locked.insert(*id) {
                skipped.push(*id);
            }
        }
        skipped
    }

    /// Unlock statistics collection for `ids`; returns the ids that were not
    /// locked (TiDB `RemoveLockedTables` skipped list).
    pub fn unlock_stats(&self, ids: &[i64]) -> Vec<i64> {
        let mut locked = self.locked.lock().expect("stats lock");
        let mut skipped = Vec::new();
        for id in ids {
            if !locked.remove(id) {
                skipped.push(*id);
            }
        }
        skipped
    }

    /// Locked table / partition ids in ascending order.
    pub fn locked_ids(&self) -> Vec<i64> {
        let mut ids: Vec<i64> = self
            .locked
            .lock()
            .expect("stats lock")
            .iter()
            .copied()
            .collect();
        ids.sort_unstable();
        ids
    }

    pub fn is_locked(&self, id: i64) -> bool {
        self.locked.lock().expect("stats lock").contains(&id)
    }

    /// Drop the lock rows of `ids` (TiDB removes them with the table).
    pub fn forget_locks(&self, ids: &[i64]) {
        let mut locked = self.locked.lock().expect("stats lock");
        for id in ids {
            locked.remove(id);
        }
    }

    pub fn update(&self, db: impl Into<String>, table: impl Into<String>, stats: Table) {
        let mut stats = stats;
        // ANALYZE refreshes count/histograms and clears the modify delta.
        stats.modify_count = 0;
        let key = (
            db.into().to_ascii_lowercase(),
            table.into().to_ascii_lowercase(),
        );
        // A fresh ANALYZE revives a soft-deleted (`DROP STATS`) table.
        let mut inner = self.inner.lock().expect("stats lock");
        let mut dropped = self.dropped.lock().expect("stats lock");
        dropped.remove(&key);
        inner.insert(key.clone(), stats);
        handle_mark_dirty(&self.changes, &key);
    }

    /// `LOAD STATS` writes only the columns and indices the JSON carries
    /// (TiDB `loadStatsFromJSON` walks the JSON table with
    /// `ForEachColumnImmutable`/`ForEachIndexImmutable` and saves each entry),
    /// so statistics recorded by an earlier `ANALYZE` survive a load that does
    /// not mention them. The meta row, however, is overwritten
    /// (`SaveMetaToStorage`).
    pub fn update_merge(&self, db: impl Into<String>, table: impl Into<String>, stats: Table) {
        let mut loaded = stats;
        loaded.modify_count = 0;
        let key = (
            db.into().to_ascii_lowercase(),
            table.into().to_ascii_lowercase(),
        );
        let mut inner = self.inner.lock().expect("stats lock");
        let mut dropped = self.dropped.lock().expect("stats lock");
        dropped.remove(&key);
        let entry = inner.entry(key.clone()).or_default();
        entry.count = loaded.count;
        entry.modify_count = 0;
        if loaded.updated_at > 0 {
            entry.updated_at = loaded.updated_at;
        }
        // `SaveMetaToStorage` leaves `stats_meta.version` untouched, so an
        // ANALYZE version survives; a first load still marks the table analyzed.
        entry.version = entry.version.max(loaded.version).max(1);
        for (name, column) in loaded.columns {
            match entry
                .columns
                .iter_mut()
                .find(|(existing, _)| existing.eq_ignore_ascii_case(&name))
            {
                Some(slot) => slot.1 = column,
                None => entry.columns.push((name, column)),
            }
        }
        for (name, index) in loaded.indices {
            match entry
                .indices
                .iter_mut()
                .find(|(existing, _)| existing.eq_ignore_ascii_case(&name))
            {
                Some(slot) => slot.1 = index,
                None => entry.indices.push((name, index)),
            }
        }
        if !loaded.part_counts.is_empty() {
            entry.part_counts = loaded.part_counts;
        }
        if !loaded.partitions.is_empty() {
            entry.partitions = loaded.partitions;
        }
        handle_mark_dirty(&self.changes, &key);
    }

    pub fn table(&self, db: &str, table: &str) -> Option<Table> {
        self.inner
            .lock()
            .expect("stats lock")
            .get(&(db.to_ascii_lowercase(), table.to_ascii_lowercase()))
            .cloned()
    }

    /// Accumulate DML delta (TiDB stats_meta.modify_count).
    pub fn add_modify(&self, db: &str, table: &str, delta: u64) {
        if delta == 0 {
            return;
        }
        let key = (db.to_ascii_lowercase(), table.to_ascii_lowercase());
        let mut inner = self.inner.lock().expect("stats lock");
        let entry = inner.entry(key.clone()).or_default();
        entry.modify_count = entry.modify_count.saturating_add(delta);
        handle_mark_dirty(&self.changes, &key);
    }

    /// Drop stats for a table (TiDB clears stats_meta on DROP TABLE).
    pub fn delete(&self, db: &str, table: &str) {
        let key = (db.to_ascii_lowercase(), table.to_ascii_lowercase());
        let mut inner = self.inner.lock().expect("stats lock");
        let mut dropped = self.dropped.lock().expect("stats lock");
        inner.remove(&key);
        dropped.remove(&key);
        handle_mark_removed(&self.changes, &key);
    }

    /// Drop every stats entry belonging to `db` (`DROP DATABASE`).
    pub fn delete_database(&self, db: &str) {
        let db = db.to_ascii_lowercase();
        let mut inner = self.inner.lock().expect("stats lock");
        let mut dropped = self.dropped.lock().expect("stats lock");
        let mut keys: Vec<(String, String)> = inner
            .keys()
            .chain(dropped.keys())
            .filter(|(schema, _)| schema == &db)
            .cloned()
            .collect();
        inner.retain(|(schema, _), _| schema != &db);
        dropped.retain(|(schema, _), _| schema != &db);
        keys.sort();
        keys.dedup();
        let mut changes = self.changes.lock().expect("stats lock");
        for key in keys {
            changes.dirty.remove(&key);
            changes.removed.insert(key);
        }
    }

    /// TiDB `DROP STATS` soft delete: zero the histogram metadata but keep the
    /// `stats_meta` / `stats_histograms` rows, and drop buckets + TopN. The
    /// planner falls back to pseudo statistics because `table()` skips these.
    pub fn soft_delete(&self, db: &str, table: &str) {
        let key = (db.to_ascii_lowercase(), table.to_ascii_lowercase());
        let mut inner = self.inner.lock().expect("stats lock");
        let mut dropped = self.dropped.lock().expect("stats lock");
        let Some(mut stats) = inner.remove(&key) else {
            return;
        };
        stats.modify_count = 0;
        for (_, column) in stats.columns.iter_mut() {
            column.ndv = 0;
            column.null_count = 0;
            column.tot_col_size = 0;
            column.part_tot_col_size.clear();
            column.histogram = Some(crate::table::Histogram::default());
            column.topn = None;
            column.value_counts = None;
        }
        for (_, index) in stats.indices.iter_mut() {
            index.ndv = 0;
            index.null_count = 0;
            index.histogram = Some(crate::table::IndexHistogram::default());
            index.topn.clear();
            index.cm_sketch = None;
            index.stats_ver = 0;
        }
        dropped.insert(key.clone(), stats);
        handle_mark_dirty(&self.changes, &key);
    }

    /// Stats rows as `mysql.stats_*` reports them: live stats, else the soft
    /// deleted snapshot of a `DROP STATS` table.
    pub fn raw_table(&self, db: &str, table: &str) -> Option<Table> {
        let key = (db.to_ascii_lowercase(), table.to_ascii_lowercase());
        if let Some(stats) = self.inner.lock().expect("stats lock").get(&key) {
            return Some(stats.clone());
        }
        self.dropped.lock().expect("stats lock").get(&key).cloned()
    }

    pub fn needs_auto_analyze(&self, db: &str, table: &str, ratio: f64) -> bool {
        self.table(db, table)
            .map(|t| t.needs_auto_analyze(ratio))
            .unwrap_or(false)
    }

    /// Legacy whole-snapshot encoding of the live tables (kept for the
    /// one-time `mstats` migration and diagnostics; new writes are per table).
    pub fn encode(&self) -> Result<Vec<u8>> {
        let inner = self.inner.lock().expect("stats lock");
        let snap: Vec<PersistTable> = inner
            .iter()
            .map(|((db, table), stats)| persist_table(db, table, stats, false))
            .collect();
        serde_json::to_vec(&snap)
            .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("encode stats: {e}")))
    }

    /// Decode the legacy whole-snapshot blob into the handle.
    pub fn decode(&self, raw: &[u8]) -> Result<()> {
        if raw.is_empty() {
            return Ok(());
        }
        let snap: Vec<PersistTable> = serde_json::from_slice(raw)
            .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("decode stats: {e}")))?;
        let mut map = HashMap::new();
        for t in snap {
            let (key, table) = load_persist_table(t);
            map.insert(key, table);
        }
        *self.inner.lock().expect("stats lock") = map;
        let mut changes = self.changes.lock().expect("stats lock");
        changes.dirty.clear();
        changes.removed.clear();
        Ok(())
    }

    /// Incremental persistence work: `(storage_key, Some(bytes))` for every
    /// dirty table (live or soft-deleted) and `(storage_key, None)` for every
    /// removed table, then clears the queue.
    pub fn drain_changes(&self) -> Result<Vec<StatsPersistOp>> {
        let inner = self.inner.lock().expect("stats lock");
        let dropped = self.dropped.lock().expect("stats lock");
        let mut changes = self.changes.lock().expect("stats lock");
        let mut dirty: Vec<(String, String)> = changes.dirty.iter().cloned().collect();
        dirty.sort();
        let mut removed: Vec<(String, String)> = changes.removed.iter().cloned().collect();
        removed.sort();
        let mut ops = Vec::with_capacity(dirty.len() + removed.len());
        for (db, table) in dirty {
            let key = stats_table_key(&db, &table);
            if let Some(stats) = inner.get(&(db.clone(), table.clone())) {
                ops.push((key, Some(encode_table(&db, &table, stats, false)?)));
            } else if let Some(stats) = dropped.get(&(db.clone(), table.clone())) {
                ops.push((key, Some(encode_table(&db, &table, stats, true)?)));
            } else {
                ops.push((key, None));
            }
        }
        for (db, table) in removed {
            ops.push((stats_table_key(&db, &table), None));
        }
        changes.dirty.clear();
        changes.removed.clear();
        Ok(ops)
    }

    /// Every live and soft-deleted table as `(storage_key, payload)`, used to
    /// migrate the legacy `mstats` snapshot to per-table keys.
    pub fn snapshot_table_entries(&self) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        let inner = self.inner.lock().expect("stats lock");
        let dropped = self.dropped.lock().expect("stats lock");
        let mut keys: Vec<(String, String)> = inner.keys().chain(dropped.keys()).cloned().collect();
        keys.sort();
        keys.dedup();
        let mut entries = Vec::with_capacity(keys.len());
        for (db, table) in keys {
            if let Some(stats) = inner.get(&(db.clone(), table.clone())) {
                entries.push((
                    stats_table_key(&db, &table),
                    encode_table(&db, &table, stats, false)?,
                ));
            } else if let Some(stats) = dropped.get(&(db.clone(), table.clone())) {
                entries.push((
                    stats_table_key(&db, &table),
                    encode_table(&db, &table, stats, true)?,
                ));
            }
        }
        Ok(entries)
    }

    /// Load per-table statistics entries (`(storage_key, payload)` pairs).
    pub fn decode_table_entries(&self, entries: &[(Vec<u8>, Vec<u8>)]) -> Result<()> {
        let mut inner = HashMap::new();
        let mut dropped = HashMap::new();
        for (key, raw) in entries {
            let payload: PersistTable = serde_json::from_slice(raw).map_err(|e| {
                Error::new(
                    ERR_UNKNOWN_ERROR,
                    format!("decode stats {:?}: {e}", String::from_utf8_lossy(key)),
                )
            })?;
            let is_dropped = payload.dropped;
            let (table_key, table) = load_persist_table(payload);
            if is_dropped {
                dropped.insert(table_key, table);
            } else {
                inner.insert(table_key, table);
            }
        }
        *self.inner.lock().expect("stats lock") = inner;
        *self.dropped.lock().expect("stats lock") = dropped;
        let mut changes = self.changes.lock().expect("stats lock");
        changes.dirty.clear();
        changes.removed.clear();
        Ok(())
    }
}

fn handle_mark_dirty(changes: &Mutex<StatsChanges>, key: &(String, String)) {
    let mut changes = changes.lock().expect("stats lock");
    changes.removed.remove(key);
    changes.dirty.insert(key.clone());
}

fn handle_mark_removed(changes: &Mutex<StatsChanges>, key: &(String, String)) {
    let mut changes = changes.lock().expect("stats lock");
    changes.dirty.remove(key);
    changes.removed.insert(key.clone());
}

fn persist_table(db: &str, table: &str, stats: &Table, dropped: bool) -> PersistTable {
    PersistTable {
        db: db.to_string(),
        table: table.to_string(),
        dropped,
        count: stats.count,
        modify_count: stats.modify_count,
        version: stats.version,
        updated_at: stats.updated_at,
        indices: stats
            .indices
            .iter()
            .map(|(name, idx)| persist_index(name, idx))
            .collect(),
        columns: stats
            .columns
            .iter()
            .map(|(name, col)| persist_column(name, col))
            .collect(),
        part_counts: stats.part_counts.clone(),
        partitions: stats
            .partitions
            .iter()
            .map(|part| PersistPartition {
                id: part.id,
                columns: part
                    .columns
                    .iter()
                    .map(|(name, col)| persist_column(name, col))
                    .collect(),
                indices: part
                    .indices
                    .iter()
                    .map(|(name, idx)| persist_index(name, idx))
                    .collect(),
            })
            .collect(),
    }
}

fn load_persist_table(t: PersistTable) -> ((String, String), Table) {
    let columns = t.columns.into_iter().map(load_column).collect();
    let indices = t.indices.into_iter().map(load_index).collect();
    let partitions = t
        .partitions
        .into_iter()
        .map(|part| PartitionStats {
            id: part.id,
            columns: part.columns.into_iter().map(load_column).collect(),
            indices: part.indices.into_iter().map(load_index).collect(),
        })
        .collect();
    (
        (t.db.to_ascii_lowercase(), t.table.to_ascii_lowercase()),
        Table {
            count: t.count,
            modify_count: t.modify_count,
            columns,
            indices,
            part_counts: t.part_counts,
            partitions,
            version: t.version,
            updated_at: t.updated_at,
        },
    )
}

fn encode_table(db: &str, table: &str, stats: &Table, dropped: bool) -> Result<Vec<u8>> {
    serde_json::to_vec(&persist_table(db, table, stats, dropped))
        .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("encode stats: {e}")))
}

impl Default for Handle {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let inner = self.inner.lock().expect("stats lock");
        f.debug_struct("Handle")
            .field("tables", &inner.len())
            .finish()
    }
}

#[derive(Serialize, Deserialize)]
struct PersistTable {
    db: String,
    table: String,
    /// Soft-deleted (`DROP STATS`) row: restored into the dropped map.
    #[serde(default)]
    dropped: bool,
    count: u64,
    #[serde(default)]
    modify_count: u64,
    version: u64,
    #[serde(default)]
    updated_at: i64,
    #[serde(default)]
    indices: Vec<PersistIndex>,
    columns: Vec<PersistColumn>,
    #[serde(default)]
    part_counts: Vec<(i64, u64)>,
    #[serde(default)]
    partitions: Vec<PersistPartition>,
}

#[derive(Serialize, Deserialize)]
struct PersistPartition {
    id: i64,
    columns: Vec<PersistColumn>,
    indices: Vec<PersistIndex>,
}

fn persist_index(name: &str, idx: &IndexStats) -> PersistIndex {
    PersistIndex {
        name: name.to_string(),
        ndv: idx.ndv,
        null_count: idx.null_count,
        histogram: idx.histogram.as_ref().map(|h| PersistIndexHist {
            ndv: h.ndv,
            buckets: h
                .buckets
                .iter()
                .map(|b| PersistIndexBucket {
                    lower: b.lower.clone(),
                    upper: b.upper.clone(),
                    count: b.count,
                    repeats: b.repeats,
                    ndv: b.ndv,
                })
                .collect(),
        }),
        topn: idx.topn.clone(),
        cm_sketch: idx.cm_sketch.clone(),
        stats_ver: idx.stats_ver,
        placeholder: idx.placeholder,
    }
}

fn load_index(i: PersistIndex) -> (String, IndexStats) {
    (
        i.name,
        IndexStats {
            ndv: i.ndv,
            null_count: i.null_count,
            histogram: i.histogram.map(|h| IndexHistogram {
                ndv: h.ndv,
                buckets: h
                    .buckets
                    .into_iter()
                    .map(|b| IndexBucket {
                        lower: b.lower,
                        upper: b.upper,
                        count: b.count,
                        repeats: b.repeats,
                        ndv: b.ndv,
                    })
                    .collect(),
            }),
            topn: i.topn,
            cm_sketch: i.cm_sketch,
            stats_ver: i.stats_ver,
            placeholder: i.placeholder,
        },
    )
}

fn persist_column(name: &str, col: &ColumnStats) -> PersistColumn {
    PersistColumn {
        name: name.to_string(),
        ndv: col.ndv,
        null_count: col.null_count,
        correlation: col.correlation,
        histogram: col.histogram.as_ref().map(|h| PersistHist {
            buckets: h
                .buckets
                .iter()
                .map(|b| PersistBucket {
                    lower: b.lower.clone(),
                    upper: b.upper.clone(),
                    count: b.count,
                    repeats: b.repeats,
                    ndv: b.ndv,
                })
                .collect(),
        }),
        topn: col.topn.as_ref().map(|t| t.items.clone()),
        value_counts: col.value_counts.clone(),
        tot_col_size: col.tot_col_size,
        part_tot_col_size: col.part_tot_col_size.clone(),
        stats_ver: col.stats_ver,
    }
}

fn load_column(c: PersistColumn) -> (String, ColumnStats) {
    (
        c.name,
        ColumnStats {
            ndv: c.ndv,
            null_count: c.null_count,
            histogram: c.histogram.map(|h| Histogram {
                ndv: c.ndv,
                buckets: h
                    .buckets
                    .into_iter()
                    .map(|b| HistogramBucket {
                        lower: b.lower,
                        upper: b.upper,
                        count: b.count,
                        repeats: b.repeats,
                        ndv: b.ndv,
                    })
                    .collect(),
            }),
            topn: c.topn.map(|items| TopN { items }),
            value_counts: c.value_counts,
            tot_col_size: c.tot_col_size,
            part_tot_col_size: c.part_tot_col_size,
            ci: false,
            correlation: c.correlation,
            cm_sketch: None,
            stats_ver: c.stats_ver,
        },
    )
}

#[derive(Serialize, Deserialize)]
struct PersistIndex {
    name: String,
    ndv: u64,
    #[serde(default)]
    null_count: u64,
    #[serde(default)]
    histogram: Option<PersistIndexHist>,
    #[serde(default)]
    topn: Vec<(Vec<u8>, u64)>,
    #[serde(default)]
    cm_sketch: Option<crate::cmsketch::CmSketch>,
    #[serde(default)]
    stats_ver: u64,
    /// The index existed at ANALYZE time (see `IndexStats::placeholder`).
    #[serde(default)]
    placeholder: bool,
}

#[derive(Serialize, Deserialize)]
struct PersistIndexHist {
    ndv: u64,
    buckets: Vec<PersistIndexBucket>,
}

#[derive(Serialize, Deserialize)]
struct PersistIndexBucket {
    lower: Vec<u8>,
    upper: Vec<u8>,
    count: u64,
    repeats: u64,
    ndv: u64,
}

#[derive(Serialize, Deserialize)]
struct PersistColumn {
    name: String,
    ndv: u64,
    null_count: u64,
    #[serde(default)]
    correlation: f64,
    #[serde(default)]
    histogram: Option<PersistHist>,
    #[serde(default)]
    topn: Option<Vec<(String, u64)>>,
    #[serde(default)]
    value_counts: Option<Vec<(String, u64)>>,
    #[serde(default)]
    tot_col_size: u64,
    #[serde(default)]
    part_tot_col_size: Vec<(i64, u64)>,
    #[serde(default)]
    stats_ver: u64,
}

#[derive(Serialize, Deserialize)]
struct PersistHist {
    buckets: Vec<PersistBucket>,
}

#[derive(Serialize, Deserialize)]
struct PersistBucket {
    lower: String,
    upper: String,
    count: u64,
    repeats: u64,
    ndv: u64,
}

#[cfg(test)]
mod locked_stats_tests {
    use super::*;

    #[test]
    fn lock_stats_reports_already_locked_ids() {
        let handle = Handle::new();
        assert!(handle.lock_stats(&[1, 2]).is_empty());
        assert_eq!(handle.lock_stats(&[2, 3]), vec![2]);
        // TiDB keeps locked ids sorted for `mysql.stats_table_locked`.
        assert_eq!(handle.locked_ids(), vec![1, 2, 3]);
        assert!(handle.is_locked(1));
        assert!(!handle.is_locked(4));
    }

    #[test]
    fn unlock_stats_reports_not_locked_ids() {
        let handle = Handle::new();
        handle.lock_stats(&[1, 2]);
        assert!(handle.unlock_stats(&[2]).is_empty());
        assert_eq!(handle.unlock_stats(&[1, 5]), vec![5]);
        assert!(handle.locked_ids().is_empty());
    }

    #[test]
    fn forget_locks_drops_dropped_table_rows() {
        let handle = Handle::new();
        handle.lock_stats(&[1, 2, 3]);
        handle.forget_locks(&[2, 3]);
        assert_eq!(handle.locked_ids(), vec![1]);
    }

    #[test]
    fn drain_changes_writes_only_dirty_and_removed_tables() {
        let handle = Handle::new();
        assert!(handle.drain_changes().unwrap().is_empty());

        let stats = Table {
            count: 12,
            ..Default::default()
        };
        handle.update("db1", "t1", stats);
        handle.update("dB1", "T2", Table::default());
        let ops = handle.drain_changes().unwrap();
        assert_eq!(ops.len(), 2);
        assert_eq!(ops[0].0, stats_table_key("db1", "t1"));
        assert!(ops[0].1.is_some());
        assert!(handle.drain_changes().unwrap().is_empty());

        // Updating one table only rewrites that table's key.
        handle.add_modify("db1", "t1", 3);
        let ops = handle.drain_changes().unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].0, stats_table_key("db1", "t1"), "t2 stays clean");
        let payload: PersistTable = serde_json::from_slice(ops[0].1.as_deref().unwrap()).unwrap();
        assert_eq!(payload.modify_count, 3);

        // Soft delete persists the dropped marker; delete emits a key removal.
        handle.soft_delete("db1", "t1");
        let ops = handle.drain_changes().unwrap();
        assert_eq!(ops.len(), 1);
        let payload: PersistTable = serde_json::from_slice(ops[0].1.as_deref().unwrap()).unwrap();
        assert!(payload.dropped);
        handle.delete("db1", "t2");
        let ops = handle.drain_changes().unwrap();
        assert_eq!(ops, vec![(stats_table_key("db1", "t2"), None)]);
    }

    #[test]
    fn table_entries_round_trip_live_and_dropped() {
        let handle = Handle::new();
        let stats = Table {
            count: 7,
            ..Default::default()
        };
        handle.update("db1", "live", stats);
        handle.update("db1", "gone", Table::default());
        handle.soft_delete("db1", "gone");

        let entries = handle.snapshot_table_entries().unwrap();
        assert_eq!(entries.len(), 2);
        let loaded = Handle::new();
        loaded.decode_table_entries(&entries).unwrap();
        assert!(loaded.table("db1", "live").is_some());
        assert!(loaded.table("db1", "gone").is_none());
        assert!(loaded.raw_table("db1", "gone").is_some());
        assert!(loaded.drain_changes().unwrap().is_empty());
    }

    #[test]
    fn delete_database_drops_live_and_soft_deleted_stats() {
        let handle = Handle::new();
        handle.update("db1", "t1", Table::default());
        handle.update("db1", "t2", Table::default());
        handle.soft_delete("db1", "t2");
        handle.update("db2", "t3", Table::default());
        handle.delete_database("Db1");
        assert!(handle.table("db1", "t1").is_none());
        assert!(handle.raw_table("db1", "t2").is_none());
        assert!(handle.table("db2", "t3").is_some());
        let ops = handle.drain_changes().unwrap();
        let removed: Vec<Vec<u8>> = ops
            .iter()
            .filter(|(_, value)| value.is_none())
            .map(|(key, _)| key.clone())
            .collect();
        assert!(removed.contains(&stats_table_key("db1", "t1")));
        assert!(removed.contains(&stats_table_key("db1", "t2")));
        assert!(!removed.contains(&stats_table_key("db2", "t3")));
    }
}
