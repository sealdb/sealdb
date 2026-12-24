/// TiKV driver (TiDB `pkg/store/driver`). Planner/Executor must not
/// import `tikv-client` types; they talk to `sealdb_kv::Storage` only.
/// Completeness wave: coprocessor, async/pipelined commit, stale read, GC,
/// Region cache. Pessimistic begin + `get_for_update` + `batch_get` landed.
/// READ COMMITTED `refresh_snapshot` uses a fresh PD TSO snapshot for plain
/// reads while keeping the underlying txn buffer for writes/locks.
use sealdb_errno::{
    ERR_LOCK_DEADLOCK, ERR_LOCK_NOWAIT, ERR_LOCK_WAIT_TIMEOUT, ERR_UNKNOWN_ERROR,
    ERR_UNKNOWN_FUNCTION, Error, Result,
};
use sealdb_kv::{LockWait, RowLock, Storage, Transaction};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tikv_client::{
    Config as TikvConfig, Key, KvPair, Snapshot, Transaction as TikvTxn, TransactionClient,
    TransactionOptions,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
/// `tikv-client` defaults its gRPC decoding limit to 4MB, while TiDB allows
/// much larger responses (e.g. domain meta scans carrying serialized stats).
const GRPC_MAX_DECODING_MESSAGE_SIZE: usize = 64 * 1024 * 1024;
const SCAN_LIMIT: u32 = 1024;

pub struct TikvStorage {
    client: TransactionClient,
    rt: Arc<tokio::runtime::Runtime>,
    pd_endpoints: Vec<String>,
}

impl TikvStorage {
    pub fn connect(pd_endpoints: &[String]) -> Result<Self> {
        if pd_endpoints.is_empty() {
            return Err(Error::new(ERR_UNKNOWN_ERROR, "empty PD endpoints"));
        }
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("sealdb-tikv")
            .build()
            .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("tokio runtime: {e}")))?;
        let pd = pd_endpoints.to_vec();
        let config = TikvConfig::default()
            .with_grpc_max_decoding_message_size(GRPC_MAX_DECODING_MESSAGE_SIZE);
        let client = match rt.block_on(async {
            tokio::time::timeout(
                CONNECT_TIMEOUT,
                TransactionClient::new_with_config(pd, config),
            )
            .await
        }) {
            Ok(Ok(client)) => client,
            Ok(Err(err)) => return Err(map_tikv_err(err)),
            Err(_) => {
                return Err(Error::new(ERR_UNKNOWN_ERROR, "timed out connecting to PD"));
            }
        };
        Ok(Self {
            client,
            rt: Arc::new(rt),
            pd_endpoints: pd_endpoints.to_vec(),
        })
    }

    /// Region-aligned split of `[start, end)` via PD HTTP locate.
    pub fn split_key_ranges(&self, start: &[u8], end: &[u8]) -> Result<Vec<crate::copr::KeyRange>> {
        crate::copr::split_key_ranges_via_pd(&self.pd_endpoints, start, end)
    }

    /// Build tipb TableScan CopTasks split by Region.
    #[allow(clippy::too_many_arguments)]
    pub fn build_table_scan_tasks(
        &self,
        start_ts: u64,
        table_id: i64,
        columns: &[crate::copr::ColumnInfo],
        output_offsets: &[i64],
        start: &[u8],
        end: &[u8],
        selection: Option<crate::copr::Selection>,
        limit: Option<u64>,
    ) -> Result<Vec<crate::copr::CopTask>> {
        crate::copr::build_table_scan_tasks(
            &self.pd_endpoints,
            start_ts,
            table_id,
            columns,
            output_offsets,
            start,
            end,
            selection,
            limit,
        )
    }

    /// Send a tipb DAG CopTask to TiKV Coprocessor (Region leader via PD).
    pub fn execute_cop_task(
        &self,
        task: &crate::copr::CopTask,
    ) -> Result<crate::copr::SelectResponse> {
        let pd = self.pd_endpoints.clone();
        let task = task.clone();
        self.rt
            .block_on(async move { crate::copr::execute_cop_task(&pd, &task).await })
    }

    /// PD HTTP client bound to this store's endpoints.
    pub fn pd_client(&self) -> crate::copr::pd::PdClient {
        crate::copr::pd::PdClient::new(self.pd_endpoints.clone())
    }

    pub fn list_stores(&self) -> Result<Vec<crate::copr::pd::PdStoreInfo>> {
        crate::copr::pd::pd_list_stores(&self.pd_endpoints)
    }

    pub fn scan_regions(
        &self,
        start_key: &[u8],
        limit: u32,
    ) -> Result<Vec<crate::copr::pd::PdRegion>> {
        crate::copr::pd::pd_scan_regions(&self.pd_endpoints, start_key, limit)
    }

    /// TiFlash MPP helper (store discovery via PD labels).
    pub fn mpp_client(&self) -> crate::copr::mpp::MppClient {
        crate::copr::mpp::MppClient::new(self.pd_endpoints.clone())
    }

    fn begin_txn(&self, pessimistic: bool) -> Result<Box<dyn Transaction>> {
        let txn = if pessimistic {
            self.rt
                .block_on(self.client.begin_pessimistic())
                .map_err(map_tikv_err)?
        } else {
            self.rt
                .block_on(self.client.begin_optimistic())
                .map_err(map_tikv_err)?
        };
        Ok(Box::new(TikvTransaction {
            inner: Some(txn),
            client: self.client.clone(),
            rt: Arc::clone(&self.rt),
            pessimistic,
            read_snapshot: None,
            writes: BTreeMap::new(),
            savepoints: Vec::new(),
        }))
    }
}

impl Storage for TikvStorage {
    fn begin(&self) -> Result<Box<dyn Transaction>> {
        self.begin_txn(false)
    }

    fn begin_pessimistic(&self) -> Result<Box<dyn Transaction>> {
        self.begin_txn(true)
    }

    /// Stale read (`AS OF TIMESTAMP`): read every key at the PD TSO that
    /// corresponds to `unix_millis`, i.e. `physical_ms << 18`. This is the
    /// same conversion TiDB applies in `oracle.GoTimeToTS`, so the snapshot
    /// sees exactly the versions committed before that wall clock.
    fn begin_stale_read(&self, unix_millis: u64) -> Result<Box<dyn Transaction>> {
        let txn = self
            .rt
            .block_on(self.client.begin_optimistic())
            .map_err(map_tikv_err)?;
        let ts = unix_millis << 18;
        let snapshot = self.client.snapshot(
            <tikv_client::Timestamp as tikv_client::TimestampExt>::from_version(ts),
            TransactionOptions::default().read_only(),
        );
        Ok(Box::new(TikvTransaction {
            inner: Some(txn),
            client: self.client.clone(),
            rt: Arc::clone(&self.rt),
            pessimistic: false,
            read_snapshot: Some(snapshot),
            writes: BTreeMap::new(),
            savepoints: Vec::new(),
        }))
    }

    fn current_timestamp(&self) -> Result<u64> {
        use tikv_client::TimestampExt;
        let ts = self
            .rt
            .block_on(self.client.current_timestamp())
            .map_err(map_tikv_err)?;
        Ok(ts.version())
    }

    /// Stale read pinned at an explicit TSO (`tidb_external_ts`, which stores
    /// a `@@tidb_current_ts` version rather than a wall clock).
    fn begin_stale_read_at(&self, ts: u64) -> Result<Box<dyn Transaction>> {
        let txn = self
            .rt
            .block_on(self.client.begin_optimistic())
            .map_err(map_tikv_err)?;
        let snapshot = self.client.snapshot(
            <tikv_client::Timestamp as tikv_client::TimestampExt>::from_version(ts),
            TransactionOptions::default().read_only(),
        );
        Ok(Box::new(TikvTransaction {
            inner: Some(txn),
            client: self.client.clone(),
            rt: Arc::clone(&self.rt),
            pessimistic: false,
            read_snapshot: Some(snapshot),
            writes: BTreeMap::new(),
            savepoints: Vec::new(),
        }))
    }
}

/// Buffered mutations: key → `Some(value)` for a write, `None` for a delete.
type WriteOverlay = BTreeMap<Vec<u8>, Option<Vec<u8>>>;

struct TikvTransaction {
    inner: Option<TikvTxn>,
    client: TransactionClient,
    rt: Arc<tokio::runtime::Runtime>,
    pessimistic: bool,
    /// When set (RC after `refresh_snapshot`), plain get/scan read at this TS.
    read_snapshot: Option<Snapshot>,
    /// Own writes so RC snapshot reads still see uncommitted mutations.
    writes: WriteOverlay,
    /// `SAVEPOINT` markers: name plus a snapshot of the write overlay.
    savepoints: Vec<(String, WriteOverlay)>,
}

impl TikvTransaction {
    fn take_txn(&mut self) -> Result<TikvTxn> {
        self.inner.take().ok_or_else(finished_txn)
    }

    fn get_for_update_wait(&mut self, key: &[u8], wait: LockWait) -> Result<Option<Vec<u8>>> {
        if let Some(overlay) = self.overlay_get(key) {
            // Still take the pessimistic lock on the live key.
            let key_owned = key.to_vec();
            let mut txn = self.take_txn()?;
            let out = self.rt.block_on(txn.get_for_update(key_owned));
            self.put_txn(txn);
            out.map_err(|err| map_tikv_err_wait(err, wait))?;
            return Ok(overlay);
        }
        let key = key.to_vec();
        let mut txn = self.take_txn()?;
        let out = self.rt.block_on(txn.get_for_update(key));
        self.put_txn(txn);
        out.map_err(|err| map_tikv_err_wait(err, wait))
    }

    fn put_txn(&mut self, txn: TikvTxn) {
        self.inner = Some(txn);
    }

    fn overlay_get(&self, key: &[u8]) -> Option<Option<Vec<u8>>> {
        self.writes.get(key).cloned()
    }

    fn scan_pairs(&mut self, start: &[u8], end: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        self.scan_pairs_inner(start, end, true)
    }

    fn scan_pairs_inner(
        &mut self,
        start: &[u8],
        end: &[u8],
        overlay: bool,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        if end <= start {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut cursor = start.to_vec();
        loop {
            let range_end = end.to_vec();
            let range_start = cursor.clone();
            let batch: Vec<(Vec<u8>, Vec<u8>)> = if let Some(snap) = self.read_snapshot.as_mut() {
                let pairs = self
                    .rt
                    .block_on(snap.scan(Key::from(range_start)..Key::from(range_end), SCAN_LIMIT));
                pairs.map_err(map_tikv_err)?.map(pair_owned).collect()
            } else {
                let mut txn = self.take_txn()?;
                let pairs = self
                    .rt
                    .block_on(txn.scan(Key::from(range_start)..Key::from(range_end), SCAN_LIMIT));
                self.put_txn(txn);
                pairs.map_err(map_tikv_err)?.map(pair_owned).collect()
            };
            let n = batch.len();
            for pair in batch {
                out.push(pair);
            }
            if n < SCAN_LIMIT as usize {
                break;
            }
            let Some((last, _)) = out.last() else {
                break;
            };
            cursor = successor(last);
            if cursor.as_slice() >= end {
                break;
            }
        }
        // Apply local overlay within [start, end): drop scanned keys we
        // mutated, then insert non-deleted overlay entries.
        if overlay {
            out.retain(|(k, _)| !self.writes.contains_key(k));
            for (key, value) in &self.writes {
                if key.as_slice() < start || key.as_slice() >= end {
                    continue;
                }
                if let Some(v) = value {
                    out.push((key.clone(), v.clone()));
                }
            }
            out.sort_by(|a, b| a.0.cmp(&b.0));
        }
        Ok(out)
    }

    /// Scan `[start, end)` at the transaction's snapshot timestamp, ignoring
    /// this transaction's buffered mutations. The underlying TiKV transaction
    /// scan reads its own pending writes, so a plain snapshot at `start_ts` is
    /// used instead (TABLESAMPLE REGIONS reads committed rows only).
    fn scan_pairs_at_start_ts(
        &mut self,
        start: &[u8],
        end: &[u8],
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        if end <= start {
            return Ok(Vec::new());
        }
        if self.read_snapshot.is_some() {
            return self.scan_pairs_inner(start, end, false);
        }
        let ts = self
            .inner
            .as_ref()
            .ok_or_else(finished_txn)?
            .start_timestamp();
        let mut snap = self
            .client
            .snapshot(ts, TransactionOptions::default().read_only());
        let mut out = Vec::new();
        let mut cursor = start.to_vec();
        loop {
            let range_start = cursor.clone();
            let range_end = end.to_vec();
            let pairs = self
                .rt
                .block_on(snap.scan(Key::from(range_start)..Key::from(range_end), SCAN_LIMIT));
            let batch: Vec<(Vec<u8>, Vec<u8>)> =
                pairs.map_err(map_tikv_err)?.map(pair_owned).collect();
            let n = batch.len();
            out.extend(batch);
            if n < SCAN_LIMIT as usize {
                break;
            }
            let Some((last, _)) = out.last() else {
                break;
            };
            cursor = successor(last);
            if cursor.as_slice() >= end {
                break;
            }
        }
        Ok(out)
    }
}

impl Transaction for TikvTransaction {
    fn dirty_keys(&self) -> Vec<Vec<u8>> {
        self.writes.keys().cloned().collect()
    }

    fn start_timestamp(&self) -> Option<u64> {
        use tikv_client::TimestampExt;
        self.inner
            .as_ref()
            .map(|txn| txn.start_timestamp().version())
    }

    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        if let Some(overlay) = self.overlay_get(key) {
            return Ok(overlay);
        }
        let key_owned = key.to_vec();
        if let Some(snap) = self.read_snapshot.as_mut() {
            let out = self.rt.block_on(snap.get(key_owned));
            return out.map_err(map_tikv_err);
        }
        let mut txn = self.take_txn()?;
        let out = self.rt.block_on(txn.get(key_owned));
        self.put_txn(txn);
        out.map_err(map_tikv_err)
    }

    fn batch_get(&mut self, keys: &[Vec<u8>]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(keys.len());
        let mut miss = Vec::new();
        for key in keys {
            match self.overlay_get(key) {
                Some(Some(value)) => out.push((key.clone(), value)),
                Some(None) => {}
                None => miss.push(key.clone()),
            }
        }
        if miss.is_empty() {
            return Ok(out);
        }
        let fetched: Vec<(Vec<u8>, Vec<u8>)> = if let Some(snap) = self.read_snapshot.as_mut() {
            let pairs = self.rt.block_on(snap.batch_get(miss));
            pairs.map_err(map_tikv_err)?.map(pair_owned).collect()
        } else {
            let mut txn = self.take_txn()?;
            let pairs = self.rt.block_on(txn.batch_get(miss));
            self.put_txn(txn);
            pairs.map_err(map_tikv_err)?.map(pair_owned).collect()
        };
        out.extend(fetched);
        Ok(out)
    }

    fn batch_get_for_update(&mut self, keys: &[Vec<u8>]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        // Overlay hits still need a lock on the live key.
        let mut out = Vec::with_capacity(keys.len());
        let mut miss = Vec::new();
        for key in keys {
            match self.overlay_get(key) {
                Some(Some(value)) => {
                    let key_owned = key.clone();
                    let mut txn = self.take_txn()?;
                    let _ = self.rt.block_on(txn.get_for_update(key_owned));
                    self.put_txn(txn);
                    out.push((key.clone(), value));
                }
                Some(None) => {
                    let key_owned = key.clone();
                    let mut txn = self.take_txn()?;
                    let _ = self.rt.block_on(txn.get_for_update(key_owned));
                    self.put_txn(txn);
                }
                None => miss.push(key.clone()),
            }
        }
        if !miss.is_empty() {
            let mut txn = self.take_txn()?;
            let pairs = self.rt.block_on(txn.batch_get_for_update(miss));
            self.put_txn(txn);
            out.extend(pairs.map_err(map_tikv_err)?.into_iter().map(pair_owned));
        }
        Ok(out)
    }

    fn set(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        let key = key.to_vec();
        let value = value.to_vec();
        self.writes.insert(key.clone(), Some(value.clone()));
        let mut txn = self.take_txn()?;
        let out = self.rt.block_on(txn.put(key, value));
        self.put_txn(txn);
        out.map_err(map_tikv_err)
    }

    fn delete(&mut self, key: &[u8]) -> Result<()> {
        let key = key.to_vec();
        self.writes.insert(key.clone(), None);
        let mut txn = self.take_txn()?;
        let out = self.rt.block_on(txn.delete(key));
        self.put_txn(txn);
        out.map_err(map_tikv_err)
    }

    fn scan(&mut self, start: &[u8], end: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        self.scan_pairs(start, end)
    }

    fn scan_first(&mut self, start: &[u8], end: &[u8]) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
        if end <= start {
            return Ok(None);
        }
        // Overlay entries in the range (sorted, so the first is the min).
        let overlay_first = self
            .writes
            .range(start.to_vec()..end.to_vec())
            .find_map(|(key, value)| value.clone().map(|value| (key.clone(), value)));
        let mut cursor = start.to_vec();
        let mut raw_first = None;
        while cursor.as_slice() < end {
            let range_end = end.to_vec();
            let range_start = cursor.clone();
            let pair: Option<(Vec<u8>, Vec<u8>)> = if let Some(snap) = self.read_snapshot.as_mut() {
                let pairs = self
                    .rt
                    .block_on(snap.scan(Key::from(range_start)..Key::from(range_end), 1));
                pairs.map_err(map_tikv_err)?.next().map(pair_owned)
            } else {
                let mut txn = self.take_txn()?;
                let pairs = self
                    .rt
                    .block_on(txn.scan(Key::from(range_start)..Key::from(range_end), 1));
                self.put_txn(txn);
                pairs.map_err(map_tikv_err)?.next().map(pair_owned)
            };
            let Some((key, value)) = pair else {
                break;
            };
            if self.writes.contains_key(key.as_slice()) {
                cursor = successor(&key);
                continue;
            }
            raw_first = Some((key, value));
            break;
        }
        Ok(match (raw_first, overlay_first) {
            (Some(raw), Some(overlay)) => {
                if raw.0 <= overlay.0 {
                    Some(raw)
                } else {
                    Some(overlay)
                }
            }
            (Some(raw), None) => Some(raw),
            (None, Some(overlay)) => Some(overlay),
            (None, None) => None,
        })
    }

    fn scan_snapshot(&mut self, start: &[u8], end: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        self.scan_pairs_at_start_ts(start, end)
    }

    fn get_for_update(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.get_for_update_wait(key, LockWait::Block)
    }

    fn get_locked(
        &mut self,
        key: &[u8],
        lock: RowLock,
        wait: LockWait,
    ) -> Result<Option<Vec<u8>>> {
        match lock {
            RowLock::None => self.get(key),
            RowLock::Share | RowLock::Exclusive => self.get_for_update_wait(key, wait),
        }
    }

    fn scan_for_update(&mut self, start: &[u8], end: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        self.scan_locked(start, end, RowLock::Exclusive, LockWait::Block)
    }

    fn scan_locked(
        &mut self,
        start: &[u8],
        end: &[u8],
        lock: RowLock,
        wait: LockWait,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        if lock == RowLock::None {
            return self.scan(start, end);
        }
        let pairs = self.scan_pairs(start, end)?;
        let mut locked = Vec::with_capacity(pairs.len());
        for (key, _) in pairs {
            if let Some(value) = self.get_for_update_wait(&key, wait)? {
                locked.push((key, value));
            }
        }
        Ok(locked)
    }

    fn set_pessimistic(&mut self) {
        self.pessimistic = true;
    }

    fn is_pessimistic(&self) -> bool {
        self.pessimistic
    }

    fn savepoint(&mut self, name: &str) -> Result<()> {
        self.savepoints
            .retain(|(sp, _)| !sp.eq_ignore_ascii_case(name));
        self.savepoints
            .push((name.to_string(), self.writes.clone()));
        Ok(())
    }

    fn rollback_to(&mut self, name: &str) -> Result<()> {
        let idx = self
            .savepoints
            .iter()
            .rposition(|(sp, _)| sp.eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                Error::new(
                    ERR_UNKNOWN_FUNCTION,
                    format!("SAVEPOINT {name} does not exist"),
                )
            })?;
        let saved = self.savepoints[idx].1.clone();
        // Re-apply the keys this statement changed so the underlying TiKV
        // mutation buffer matches the savepoint snapshot again.
        let mut changes: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
        for (key, now) in &self.writes {
            let want = saved.get(key).cloned().flatten();
            if now.clone() != want {
                changes.push((key.clone(), want));
            }
        }
        if !changes.is_empty() {
            let mut txn = self.take_txn()?;
            for (key, want) in changes {
                let out = match want {
                    Some(value) => self.rt.block_on(txn.put(key, value)),
                    None => self.rt.block_on(txn.delete(key)),
                };
                out.map_err(map_tikv_err)?;
            }
            self.put_txn(txn);
        }
        self.writes = saved;
        self.savepoints.truncate(idx + 1);
        Ok(())
    }

    fn release_savepoint(&mut self, name: &str) -> Result<()> {
        let idx = self
            .savepoints
            .iter()
            .rposition(|(sp, _)| sp.eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                Error::new(
                    ERR_UNKNOWN_FUNCTION,
                    format!("SAVEPOINT {name} does not exist"),
                )
            })?;
        self.savepoints.truncate(idx);
        Ok(())
    }

    fn commit(&mut self) -> Result<()> {
        let mut txn = self.inner.take().ok_or_else(finished_txn)?;
        self.read_snapshot = None;
        self.writes.clear();
        self.savepoints.clear();
        self.rt
            .block_on(txn.commit())
            .map(|_| ())
            .map_err(map_tikv_err)
    }

    fn rollback(&mut self) -> Result<()> {
        self.read_snapshot = None;
        self.writes.clear();
        self.savepoints.clear();
        let Some(mut txn) = self.inner.take() else {
            return Ok(());
        };
        self.rt.block_on(txn.rollback()).map_err(map_tikv_err)
    }

    fn refresh_snapshot(&mut self) -> Result<()> {
        // RC statement snapshot: new PD TSO for subsequent plain reads.
        // Writes stay in `writes` + the underlying txn buffer.
        let ts = self
            .rt
            .block_on(self.client.current_timestamp())
            .map_err(map_tikv_err)?;
        self.read_snapshot = Some(
            self.client
                .snapshot(ts, TransactionOptions::default().read_only()),
        );
        Ok(())
    }
}

impl Drop for TikvTransaction {
    fn drop(&mut self) {
        self.read_snapshot = None;
        self.writes.clear();
        self.savepoints.clear();
        if let Some(mut txn) = self.inner.take() {
            let _ = self.rt.block_on(txn.rollback());
        }
    }
}

fn pair_owned(pair: KvPair) -> (Vec<u8>, Vec<u8>) {
    let key = pair.key().clone();
    let value = pair.value().clone();
    (Vec::<u8>::from(key), value)
}

fn successor(key: &[u8]) -> Vec<u8> {
    let mut next = key.to_vec();
    next.push(0);
    next
}

fn finished_txn() -> Error {
    Error::new(ERR_UNKNOWN_ERROR, "transaction already finished")
}

fn map_tikv_err_wait(err: tikv_client::Error, wait: LockWait) -> Error {
    if wait == LockWait::Nowait {
        let lower = err.to_string().to_ascii_lowercase();
        if lower.contains("pessimisticlock")
            || lower.contains("resolvelock")
            || lower.contains("locked")
            || lower.contains("nowait")
        {
            return Error::new(
                ERR_LOCK_NOWAIT,
                "Statement aborted because lock(s) could not be acquired immediately and NOWAIT is set.",
            );
        }
    }
    map_tikv_err(err)
}

fn map_tikv_err(err: tikv_client::Error) -> Error {
    let msg = err.to_string();
    let lower = msg.to_ascii_lowercase();
    if lower.contains("writeconflict") || lower.contains("write conflict") {
        // TiKV reports its own key/TS details; render TiDB's errno-9007 shape so
        // both storage engines answer a conflict the same way.
        sealdb_kv::kv::write_conflict_error(0, 0)
    } else if lower.contains("deadlock") {
        Error::new(ERR_LOCK_DEADLOCK, msg)
    } else if lower.contains("nowait") {
        Error::new(ERR_LOCK_NOWAIT, msg)
    } else if lower.contains("lock") && (lower.contains("timeout") || lower.contains("wait")) {
        Error::new(ERR_LOCK_WAIT_TIMEOUT, msg)
    } else {
        Error::new(ERR_UNKNOWN_ERROR, format!("tikv: {msg}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tikv_rc_refresh_snapshot_if_available() {
        let store = match TikvStorage::connect(&["127.0.0.1:2379".to_string()]) {
            Ok(store) => store,
            Err(err) => {
                eprintln!("skip live tikv rc refresh: {err}");
                return;
            }
        };
        let key = format!(
            "sealdb:test:rc:{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )
        .into_bytes();

        let mut setup = store.begin().unwrap();
        setup.set(&key, b"v1").unwrap();
        setup.commit().unwrap();

        let mut a = store.begin().unwrap();
        a.refresh_snapshot().unwrap();
        assert_eq!(a.get(&key).unwrap(), Some(b"v1".to_vec()));

        let mut b = store.begin().unwrap();
        b.set(&key, b"v2").unwrap();
        b.commit().unwrap();

        // Without refresh, RR-style txn start_ts would still see v1; after
        // refresh, RC reads at a new PD TSO and must observe v2.
        a.refresh_snapshot().unwrap();
        assert_eq!(a.get(&key).unwrap(), Some(b"v2".to_vec()));
        a.rollback().unwrap();

        let mut cleanup = store.begin().unwrap();
        cleanup.delete(&key).unwrap();
        cleanup.commit().unwrap();
    }
}
