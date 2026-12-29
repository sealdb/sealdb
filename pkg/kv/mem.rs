use super::kv::{LockWait, RowLock, Storage, Transaction};
use sealdb_errno::{
    ERR_LOCK_DEADLOCK, ERR_LOCK_NOWAIT, ERR_LOCK_WAIT_TIMEOUT, ERR_UNKNOWN_FUNCTION, Error, Result,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

/// Committed version chains keyed by user key. Shared between the store and
/// every transaction: a transaction reads its snapshot by filtering this map
/// on `commit_ts` / `commit_millis` instead of deep-cloning it at begin.
type DataMap = BTreeMap<Vec<u8>, Vec<VersionedValue>>;

/// How a transaction projects its snapshot out of the shared version chains.
#[derive(Clone, Copy)]
enum SnapshotMode {
    /// Repeatable Read at `read_ts` (also Read Committed after a
    /// `refresh_snapshot`, which advances `read_ts`).
    ReadTs,
    /// `AS OF TIMESTAMP` stale read pinned at a wall clock (unix millis).
    StaleMillis { millis: u64, max_ts: u64 },
    /// Stale read pinned at a logical timestamp (`tidb_external_ts`).
    StaleTs(u64),
}

#[derive(Clone, Default)]
struct VersionedValue {
    commit_ts: u64,
    /// Wall-clock commit time (unix millis) for `AS OF TIMESTAMP` snapshots.
    commit_millis: u64,
    value: Option<Vec<u8>>,
}

/// Value visible at `start_ts`: newest version committed at or before it.
fn value_at(versions: &[VersionedValue], start_ts: u64) -> Option<Vec<u8>> {
    versions
        .iter()
        .rev()
        .find(|v| v.commit_ts <= start_ts)
        .and_then(|v| v.value.clone())
}

/// Newest committed value (used by lock reads and write-conflict checks).
fn latest_committed(versions: &[VersionedValue]) -> Option<Vec<u8>> {
    versions.last().and_then(|v| v.value.clone())
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Default)]
struct KeyLock {
    exclusive: Option<u64>,
    shared: HashSet<u64>,
}

impl KeyLock {
    fn is_empty(&self) -> bool {
        self.exclusive.is_none() && self.shared.is_empty()
    }
}

#[derive(Default)]
struct Store {
    next_ts: u64,
    locks: HashMap<Vec<u8>, KeyLock>,
    /// Waiter start_ts → lock-holder start_ts (wait-for graph).
    wait_for: HashMap<u64, HashSet<u64>>,
}

#[derive(Clone)]
pub struct MemStorage {
    store: Arc<Mutex<Store>>,
    /// Committed version chains, guarded separately from `store` so
    /// concurrent snapshot readers share it without cloning (AU-033).
    data: Arc<RwLock<DataMap>>,
    wait: Arc<Condvar>,
}

impl Default for MemStorage {
    fn default() -> Self {
        Self {
            store: Arc::new(Mutex::new(Store::default())),
            data: Arc::new(RwLock::new(DataMap::new())),
            wait: Arc::new(Condvar::new()),
        }
    }
}

impl MemStorage {
    pub fn new() -> Self {
        Self::default()
    }

    fn begin_txn(&self, pessimistic: bool) -> Result<Box<dyn Transaction>> {
        let mut store = self.store.lock().expect("mem kv");
        store.next_ts += 1;
        let start_ts = store.next_ts;
        Ok(Box::new(MemTransaction {
            store: Arc::clone(&self.store),
            data: Arc::clone(&self.data),
            wait: Arc::clone(&self.wait),
            start_ts,
            read_ts: start_ts,
            mode: SnapshotMode::ReadTs,
            writes: BTreeMap::new(),
            deletes: HashSet::new(),
            locked: HashSet::new(),
            for_update: HashSet::new(),
            savepoints: Vec::new(),
            pessimistic,
        }))
    }

    /// Stale-read snapshot: only versions committed before `unix_millis`
    /// are visible. Millisecond-resolution commits at exactly the stale
    /// timestamp stay invisible, matching TiDB's TSO ordering
    /// (`ts = ms << 18 | logical`).
    fn begin_stale(&self, unix_millis: u64) -> Result<Box<dyn Transaction>> {
        let mut store = self.store.lock().expect("mem kv");
        store.next_ts += 1;
        let start_ts = store.next_ts;
        Ok(Box::new(MemTransaction {
            store: Arc::clone(&self.store),
            data: Arc::clone(&self.data),
            wait: Arc::clone(&self.wait),
            start_ts,
            read_ts: start_ts,
            mode: SnapshotMode::StaleMillis {
                millis: unix_millis,
                max_ts: start_ts,
            },
            writes: BTreeMap::new(),
            deletes: HashSet::new(),
            locked: HashSet::new(),
            for_update: HashSet::new(),
            savepoints: Vec::new(),
            pessimistic: false,
        }))
    }

    /// Stale-read snapshot pinned at a logical timestamp (`tidb_external_ts`):
    /// keep the versions committed at or before `ts`, i.e. the rows a
    /// transaction that started at `ts` would have seen.
    fn begin_stale_at(&self, ts: u64) -> Result<Box<dyn Transaction>> {
        let mut store = self.store.lock().expect("mem kv");
        store.next_ts += 1;
        let start_ts = store.next_ts;
        Ok(Box::new(MemTransaction {
            store: Arc::clone(&self.store),
            data: Arc::clone(&self.data),
            wait: Arc::clone(&self.wait),
            start_ts,
            read_ts: start_ts,
            mode: SnapshotMode::StaleTs(ts.min(start_ts)),
            writes: BTreeMap::new(),
            deletes: HashSet::new(),
            locked: HashSet::new(),
            for_update: HashSet::new(),
            savepoints: Vec::new(),
            pessimistic: false,
        }))
    }
}

impl Storage for MemStorage {
    fn begin(&self) -> Result<Box<dyn Transaction>> {
        self.begin_txn(false)
    }

    fn begin_pessimistic(&self) -> Result<Box<dyn Transaction>> {
        self.begin_txn(true)
    }

    fn begin_stale_read(&self, unix_millis: u64) -> Result<Box<dyn Transaction>> {
        self.begin_stale(unix_millis)
    }

    fn begin_stale_read_at(&self, ts: u64) -> Result<Box<dyn Transaction>> {
        self.begin_stale_at(ts)
    }

    fn current_timestamp(&self) -> Result<u64> {
        let mut store = self.store.lock().expect("mem kv");
        store.next_ts += 1;
        Ok(store.next_ts)
    }
}

/// Buffered write state captured by `SAVEPOINT`.
struct Savepoint {
    name: String,
    writes: BTreeMap<Vec<u8>, Vec<u8>>,
    deletes: HashSet<Vec<u8>>,
    locked: HashSet<Vec<u8>>,
    for_update: HashSet<Vec<u8>>,
}

/// In-memory optimistic/pessimistic Repeatable Read.
/// Completeness wave / not this feature: 2PC/TiKV TSO.
/// Each key keeps its commit history so `AS OF TIMESTAMP` can read a past
/// snapshot; plain transactions read at their `start_ts`.
/// `SEALDB_LOCK_WAIT_MS` (default 50) caps blocking wait. Deadlock is a
/// wait-for cycle (errno 1213).
struct MemTransaction {
    store: Arc<Mutex<Store>>,
    /// Shared committed version chains; the snapshot is a read-time filter
    /// (`read_ts` / `mode`) rather than a private deep clone.
    data: Arc<RwLock<DataMap>>,
    wait: Arc<Condvar>,
    start_ts: u64,
    /// Read timestamp for snapshot reads. `READ COMMITTED` advances it per
    /// statement (`refresh_snapshot`); write-conflict checks keep `start_ts`.
    read_ts: u64,
    mode: SnapshotMode,
    writes: BTreeMap<Vec<u8>, Vec<u8>>,
    deletes: HashSet<Vec<u8>>,
    locked: HashSet<Vec<u8>>,
    /// Keys read under `FOR UPDATE` in an optimistic transaction; commit
    /// verifies none of them changed since `start_ts` (errno 9007).
    for_update: HashSet<Vec<u8>>,
    savepoints: Vec<Savepoint>,
    pessimistic: bool,
}

impl MemTransaction {
    fn latest_value(
        data: &DataMap,
        writes: &BTreeMap<Vec<u8>, Vec<u8>>,
        deletes: &HashSet<Vec<u8>>,
        key: &[u8],
    ) -> Option<Vec<u8>> {
        if deletes.contains(key) {
            return None;
        }
        if let Some(v) = writes.get(key) {
            return Some(v.clone());
        }
        data.get(key).and_then(|v| latest_committed(v))
    }

    /// Project this transaction's snapshot view out of one key's version
    /// chain. Equivalent to filtering a private clone at begin time.
    fn visible_in(&self, versions: &[VersionedValue]) -> Option<Vec<u8>> {
        match self.mode {
            SnapshotMode::ReadTs => value_at(versions, self.read_ts),
            SnapshotMode::StaleMillis { millis, max_ts } => versions
                .iter()
                .rev()
                .find(|v| v.commit_millis < millis && v.commit_ts <= max_ts)
                .and_then(|v| v.value.clone()),
            SnapshotMode::StaleTs(ts) => value_at(versions, ts),
        }
    }

    /// Current-read scan used by optimistic locking reads: latest committed
    /// versions plus this transaction's own writes, skipping deletes.
    fn scan_latest(&self, start: &[u8], end: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut out = BTreeMap::new();
        {
            let data = self.data.read().expect("mem kv");
            for (k, versions) in data.range(start.to_vec()..end.to_vec()) {
                if self.deletes.contains(k) {
                    continue;
                }
                if let Some(v) = self.writes.get(k) {
                    out.insert(k.clone(), v.clone());
                } else if let Some(v) = latest_committed(versions) {
                    out.insert(k.clone(), v);
                }
            }
        }
        for (k, v) in self.writes.range(start.to_vec()..end.to_vec()) {
            if !self.deletes.contains(k) {
                out.insert(k.clone(), v.clone());
            }
        }
        out.into_iter().collect()
    }

    /// Value this transaction sees for `key` (own writes, then snapshot).
    fn visible_value(&self, key: &[u8]) -> Option<Vec<u8>> {
        if self.deletes.contains(key) {
            return None;
        }
        if let Some(v) = self.writes.get(key) {
            return Some(v.clone());
        }
        let data = self.data.read().expect("mem kv");
        data.get(key).and_then(|versions| self.visible_in(versions))
    }

    fn lock_wait_timeout() -> Duration {
        let ms = std::env::var("SEALDB_LOCK_WAIT_MS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(50);
        Duration::from_millis(ms)
    }

    fn conflicts(store: &Store, start_ts: u64, key: &[u8], exclusive: bool) -> bool {
        !Self::holders(store, start_ts, key, exclusive).is_empty()
    }

    fn holders(store: &Store, start_ts: u64, key: &[u8], exclusive: bool) -> HashSet<u64> {
        let mut out = HashSet::new();
        let Some(entry) = store.locks.get(key) else {
            return out;
        };
        if let Some(owner) = entry.exclusive
            && owner != start_ts
        {
            out.insert(owner);
        }
        if exclusive {
            out.extend(
                entry
                    .shared
                    .iter()
                    .copied()
                    .filter(|owner| *owner != start_ts),
            );
        }
        out
    }

    fn wait_for_cycle(store: &Store, start: u64) -> bool {
        fn dfs(
            graph: &HashMap<u64, HashSet<u64>>,
            node: u64,
            visiting: &mut HashSet<u64>,
            done: &mut HashSet<u64>,
        ) -> bool {
            if done.contains(&node) {
                return false;
            }
            if !visiting.insert(node) {
                return true;
            }
            if let Some(next) = graph.get(&node) {
                for owner in next {
                    if dfs(graph, *owner, visiting, done) {
                        return true;
                    }
                }
            }
            visiting.remove(&node);
            done.insert(node);
            false
        }
        dfs(
            &store.wait_for,
            start,
            &mut HashSet::new(),
            &mut HashSet::new(),
        )
    }

    fn take(
        store: &mut Store,
        locked: &mut HashSet<Vec<u8>>,
        start_ts: u64,
        key: &[u8],
        exclusive: bool,
    ) {
        let entry = store.locks.entry(key.to_vec()).or_default();
        if exclusive {
            entry.shared.remove(&start_ts);
            entry.exclusive = Some(start_ts);
        } else if entry.exclusive.is_none() {
            entry.shared.insert(start_ts);
        }
        locked.insert(key.to_vec());
    }

    /// Exclusive lock for `FOR UPDATE` / pessimistic writes; shared for
    /// `FOR SHARE`. `LockWait::Block` waits until the holder releases or
    /// `SEALDB_LOCK_WAIT_MS` elapses (errno 1205).
    fn lock_key(&mut self, key: &[u8], exclusive: bool, wait: LockWait) -> Result<bool> {
        self.wait_lock_key(key, exclusive, wait, true)
    }

    /// Wait until no other transaction holds a conflicting lock on `key`.
    /// With `acquire == false` the lock is not taken (optimistic
    /// `SELECT ... FOR UPDATE` records the read for commit-time conflict
    /// checks instead of blocking writers).
    fn wait_lock_key(
        &mut self,
        key: &[u8],
        exclusive: bool,
        wait: LockWait,
        acquire: bool,
    ) -> Result<bool> {
        let store = Arc::clone(&self.store);
        let cond = Arc::clone(&self.wait);
        let start_ts = self.start_ts;
        let mut guard = store.lock().expect("mem kv");
        let deadline = Instant::now() + Self::lock_wait_timeout();
        loop {
            if !Self::conflicts(&guard, start_ts, key, exclusive) {
                if acquire {
                    Self::take(&mut guard, &mut self.locked, start_ts, key, exclusive);
                }
                return Ok(true);
            }
            match wait {
                LockWait::SkipLocked => return Ok(false),
                LockWait::Nowait => {
                    return Err(Error::new(
                        ERR_LOCK_NOWAIT,
                        "Statement aborted because lock(s) could not be acquired immediately and NOWAIT is set.",
                    ));
                }
                LockWait::Block => {
                    let holders = Self::holders(&guard, start_ts, key, exclusive);
                    guard.wait_for.entry(start_ts).or_default().extend(holders);
                    if Self::wait_for_cycle(&guard, start_ts) {
                        guard.wait_for.remove(&start_ts);
                        return Err(Error::new(
                            ERR_LOCK_DEADLOCK,
                            "Deadlock found when trying to get lock; try restarting transaction",
                        ));
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        guard.wait_for.remove(&start_ts);
                        return Err(Error::new(
                            ERR_LOCK_WAIT_TIMEOUT,
                            "Lock wait timeout exceeded; try restarting transaction",
                        ));
                    }
                    let (mut g, timed) = cond
                        .wait_timeout(guard, deadline.saturating_duration_since(now))
                        .expect("mem kv wait");
                    g.wait_for.remove(&start_ts);
                    guard = g;
                    if timed.timed_out() {
                        return Err(Error::new(
                            ERR_LOCK_WAIT_TIMEOUT,
                            "Lock wait timeout exceeded; try restarting transaction",
                        ));
                    }
                }
            }
        }
    }

    fn notify_waiters(&self) {
        self.wait.notify_all();
    }

    fn release_one(store: &mut Store, start_ts: u64, key: &[u8]) {
        let Some(entry) = store.locks.get_mut(key) else {
            return;
        };
        if entry.exclusive == Some(start_ts) {
            entry.exclusive = None;
        }
        entry.shared.remove(&start_ts);
        if entry.is_empty() {
            store.locks.remove(key);
        }
    }

    fn release_locks(&mut self) {
        if self.locked.is_empty() {
            return;
        }
        {
            let mut store = self.store.lock().expect("mem kv");
            for key in self.locked.drain() {
                Self::release_one(&mut store, self.start_ts, &key);
            }
        }
        self.notify_waiters();
    }

    fn scan_with_lock(
        &mut self,
        start: &[u8],
        end: &[u8],
        exclusive: bool,
        wait: LockWait,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        let mut keys = {
            let data = self.data.read().expect("mem kv");
            let mut keys = Vec::new();
            for (k, versions) in data.range(start.to_vec()..end.to_vec()) {
                if self.deletes.contains(k) {
                    continue;
                }
                if self.writes.contains_key(k) || latest_committed(versions).is_some() {
                    keys.push(k.clone());
                }
            }
            for k in self.writes.keys() {
                if k.as_slice() >= start && k.as_slice() < end && !keys.iter().any(|ek| ek == k) {
                    keys.push(k.clone());
                }
            }
            keys
        };
        let mut out = Vec::new();
        for key in keys.drain(..) {
            if !self.lock_key(&key, exclusive, wait)? {
                continue;
            }
            let data = self.data.read().expect("mem kv");
            if let Some(value) = Self::latest_value(&data, &self.writes, &self.deletes, &key) {
                out.push((key, value));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }
}

impl Transaction for MemTransaction {
    fn dirty_keys(&self) -> Vec<Vec<u8>> {
        self.writes
            .keys()
            .chain(self.deletes.iter())
            .cloned()
            .collect()
    }

    fn start_timestamp(&self) -> Option<u64> {
        Some(self.start_ts)
    }

    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        Ok(self.visible_value(key))
    }

    fn set(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        if self.pessimistic {
            self.lock_key(key, true, LockWait::Block)?;
        }
        self.deletes.remove(key);
        self.writes.insert(key.to_vec(), value.to_vec());
        Ok(())
    }

    fn delete(&mut self, key: &[u8]) -> Result<()> {
        if self.pessimistic {
            self.lock_key(key, true, LockWait::Block)?;
        }
        self.writes.remove(key);
        self.deletes.insert(key.to_vec());
        Ok(())
    }

    fn scan(&mut self, start: &[u8], end: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        let mut out = BTreeMap::new();
        {
            let data = self.data.read().expect("mem kv");
            for (k, versions) in data.range(start.to_vec()..end.to_vec()) {
                if self.deletes.contains(k) {
                    continue;
                }
                let value = self
                    .writes
                    .get(k)
                    .cloned()
                    .or_else(|| self.visible_in(versions));
                if let Some(value) = value {
                    out.insert(k.clone(), value);
                }
            }
        }
        for (k, v) in self.writes.range(start.to_vec()..end.to_vec()) {
            if !self.deletes.contains(k) {
                out.insert(k.clone(), v.clone());
            }
        }
        Ok(out.into_iter().collect())
    }

    fn scan_first(&mut self, start: &[u8], end: &[u8]) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
        if end <= start {
            return Ok(None);
        }
        let snapshot_first = {
            let data = self.data.read().expect("mem kv");
            data.range(start.to_vec()..end.to_vec())
                .find_map(|(k, versions)| {
                    if self.deletes.contains(k) {
                        return None;
                    }
                    let value = self
                        .writes
                        .get(k)
                        .cloned()
                        .or_else(|| self.visible_in(versions));
                    value.map(|value| (k.clone(), value))
                })
        };
        let write_first = self
            .writes
            .range(start.to_vec()..end.to_vec())
            .next()
            .map(|(k, v)| (k.clone(), v.clone()));
        Ok(match (snapshot_first, write_first) {
            (Some(snapshot), Some(written)) => {
                if snapshot.0 <= written.0 {
                    Some(snapshot)
                } else {
                    Some(written)
                }
            }
            (Some(snapshot), None) => Some(snapshot),
            (None, Some(written)) => Some(written),
            (None, None) => None,
        })
    }

    fn scan_snapshot(&mut self, start: &[u8], end: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        let data = self.data.read().expect("mem kv");
        let mut out = Vec::new();
        for (k, versions) in data.range(start.to_vec()..end.to_vec()) {
            if let Some(value) = self.visible_in(versions) {
                out.push((k.clone(), value));
            }
        }
        Ok(out)
    }

    fn get_for_update(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.get_locked(key, RowLock::Exclusive, LockWait::Block)
    }

    fn scan_for_update(&mut self, start: &[u8], end: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        self.scan_locked(start, end, RowLock::Exclusive, LockWait::Block)
    }

    fn get_for_share(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.get_locked(key, RowLock::Share, LockWait::Block)
    }

    fn scan_for_share(&mut self, start: &[u8], end: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        self.scan_locked(start, end, RowLock::Share, LockWait::Block)
    }

    fn get_locked(&mut self, key: &[u8], lock: RowLock, wait: LockWait) -> Result<Option<Vec<u8>>> {
        if lock == RowLock::None {
            return self.get(key);
        }
        if !self.pessimistic {
            // Optimistic `FOR UPDATE` does not acquire a lock, but an existing
            // lock held by a pessimistic transaction still blocks / answers
            // NOWAIT and SKIP LOCKED just like a locking read.
            if !self.wait_lock_key(key, lock == RowLock::Exclusive, wait, false)? {
                return Ok(None);
            }
            self.for_update.insert(key.to_vec());
            // Locking reads return the latest committed version even inside
            // an optimistic transaction's repeatable-read snapshot.
            let data = self.data.read().expect("mem kv");
            return Ok(Self::latest_value(&data, &self.writes, &self.deletes, key));
        }
        if !self.lock_key(key, lock == RowLock::Exclusive, wait)? {
            return Ok(None);
        }
        let data = self.data.read().expect("mem kv");
        Ok(Self::latest_value(&data, &self.writes, &self.deletes, key))
    }

    fn scan_locked(
        &mut self,
        start: &[u8],
        end: &[u8],
        lock: RowLock,
        wait: LockWait,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        match lock {
            RowLock::None => self.scan(start, end),
            RowLock::Exclusive if !self.pessimistic => {
                let rows = self.scan_latest(start, end);
                let mut kept = Vec::with_capacity(rows.len());
                for (key, value) in rows {
                    if !self.wait_lock_key(&key, true, wait, false)? {
                        continue;
                    }
                    self.for_update.insert(key.clone());
                    kept.push((key, value));
                }
                Ok(kept)
            }
            RowLock::Share if !self.pessimistic => {
                let rows = self.scan_latest(start, end);
                let mut kept = Vec::with_capacity(rows.len());
                for (key, value) in rows {
                    if !self.wait_lock_key(&key, false, wait, false)? {
                        continue;
                    }
                    kept.push((key, value));
                }
                Ok(kept)
            }
            RowLock::Exclusive => self.scan_with_lock(start, end, true, wait),
            RowLock::Share => self.scan_with_lock(start, end, false, wait),
        }
    }

    fn set_pessimistic(&mut self) {
        self.pessimistic = true;
    }

    fn is_pessimistic(&self) -> bool {
        self.pessimistic
    }

    fn commit(&mut self) -> Result<()> {
        // Lock order: `store` (timestamps / row locks) then `data` (version
        // chains). Readers only take `data`, so they never invert it.
        let mut store = self.store.lock().expect("mem kv");
        let mut data = self.data.write().expect("mem kv");
        for key in self
            .writes
            .keys()
            .chain(self.deletes.iter())
            .chain(self.for_update.iter())
        {
            if self.locked.contains(key) {
                continue;
            }
            if let Some(current) = data.get(key).and_then(|versions| versions.last())
                && current.commit_ts > self.start_ts
            {
                return Err(super::kv::write_conflict_error(
                    self.start_ts,
                    current.commit_ts,
                ));
            }
        }
        store.next_ts += 1;
        let commit_ts = store.next_ts;
        let commit_millis = now_millis();
        for k in std::mem::take(&mut self.deletes) {
            data.entry(k).or_default().push(VersionedValue {
                commit_ts,
                commit_millis,
                value: None,
            });
        }
        for (k, v) in std::mem::take(&mut self.writes) {
            data.entry(k).or_default().push(VersionedValue {
                commit_ts,
                commit_millis,
                value: Some(v),
            });
        }
        drop(data);
        for key in self.locked.drain() {
            Self::release_one(&mut store, self.start_ts, &key);
        }
        drop(store);
        self.notify_waiters();
        Ok(())
    }

    fn rollback(&mut self) -> Result<()> {
        self.writes.clear();
        self.deletes.clear();
        self.for_update.clear();
        self.savepoints.clear();
        self.release_locks();
        Ok(())
    }

    /// Snapshot current writes/deletes/locks under `name` (replacing a prior
    /// marker of the same name, matching MySQL SAVEPOINT semantics).
    fn savepoint(&mut self, name: &str) -> Result<()> {
        self.savepoints
            .retain(|sp| !sp.name.eq_ignore_ascii_case(name));
        self.savepoints.push(Savepoint {
            name: name.to_string(),
            writes: self.writes.clone(),
            deletes: self.deletes.clone(),
            locked: self.locked.clone(),
            for_update: self.for_update.clone(),
        });
        Ok(())
    }

    /// Restore the write set at `name`, release locks taken after it, and
    /// keep the named marker so ROLLBACK TO can be repeated.
    fn rollback_to(&mut self, name: &str) -> Result<()> {
        let idx = self
            .savepoints
            .iter()
            .rposition(|sp| sp.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                Error::new(
                    ERR_UNKNOWN_FUNCTION,
                    format!("SAVEPOINT {name} does not exist"),
                )
            })?;
        let sp = &self.savepoints[idx];
        self.writes = sp.writes.clone();
        self.deletes = sp.deletes.clone();
        self.for_update = sp.for_update.clone();
        let keep = sp.locked.clone();
        let extra: Vec<_> = self.locked.difference(&keep).cloned().collect();
        {
            let mut store = self.store.lock().expect("mem kv");
            for key in extra {
                Self::release_one(&mut store, self.start_ts, &key);
                self.locked.remove(&key);
            }
        }
        self.notify_waiters();
        self.savepoints.truncate(idx + 1);
        Ok(())
    }

    /// Drop `name` and later markers. Buffered writes are left unchanged.
    fn release_savepoint(&mut self, name: &str) -> Result<()> {
        let idx = self
            .savepoints
            .iter()
            .rposition(|sp| sp.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                Error::new(
                    ERR_UNKNOWN_FUNCTION,
                    format!("SAVEPOINT {name} does not exist"),
                )
            })?;
        self.savepoints.truncate(idx);
        Ok(())
    }

    fn refresh_snapshot(&mut self) -> Result<()> {
        let mut store = self.store.lock().expect("mem kv");
        store.next_ts += 1;
        self.read_ts = store.next_ts;
        self.mode = SnapshotMode::ReadTs;
        Ok(())
    }
}

impl Drop for MemTransaction {
    fn drop(&mut self) {
        self.release_locks();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_stale_read_sees_past_snapshot() {
        let storage = MemStorage::new();
        let mut setup = storage.begin().unwrap();
        setup.set(b"k", b"v1").unwrap();
        setup.commit().unwrap();

        // A stale read "now" sees the committed row.
        std::thread::sleep(std::time::Duration::from_millis(2));
        let now = now_millis();
        let mut stale = storage.begin_stale_read(now).unwrap();
        assert_eq!(stale.get(b"k").unwrap(), Some(b"v1".to_vec()));
        stale.commit().unwrap();

        // Sleep so the next commit lands in a later millisecond; a snapshot
        // taken before it must not see the new version.
        std::thread::sleep(std::time::Duration::from_millis(5));
        let before_update = now_millis();
        std::thread::sleep(std::time::Duration::from_millis(5));

        let mut update = storage.begin().unwrap();
        update.set(b"k", b"v2").unwrap();
        update.set(b"new", b"x").unwrap();
        update.commit().unwrap();

        let mut stale = storage.begin_stale_read(before_update).unwrap();
        assert_eq!(stale.get(b"k").unwrap(), Some(b"v1".to_vec()));
        assert_eq!(stale.get(b"new").unwrap(), None);
        assert_eq!(
            stale.scan(b"", b"z").unwrap(),
            vec![(b"k".to_vec(), b"v1".to_vec())]
        );
        stale.commit().unwrap();

        // The latest snapshot sees the update.
        let mut fresh = storage.begin().unwrap();
        assert_eq!(fresh.get(b"k").unwrap(), Some(b"v2".to_vec()));
    }

    #[test]
    fn test_optimistic_rr_snapshot_and_conflict() {
        let storage = MemStorage::new();
        let mut setup = storage.begin().unwrap();
        setup.set(b"k", b"v1").unwrap();
        setup.commit().unwrap();

        let mut a = storage.begin().unwrap();
        assert_eq!(a.get(b"k").unwrap(), Some(b"v1".to_vec()));

        let mut b = storage.begin().unwrap();
        b.set(b"k", b"v2").unwrap();
        b.commit().unwrap();

        assert_eq!(a.get(b"k").unwrap(), Some(b"v1".to_vec()));
        a.set(b"k", b"v3").unwrap();
        let err = a.commit().unwrap_err();
        assert_eq!(err.code, sealdb_errno::ERR_WRITE_CONFLICT);
    }

    #[test]
    fn test_pessimistic_for_update_lock() {
        let storage = MemStorage::new();
        let mut setup = storage.begin().unwrap();
        setup.set(b"k", b"v1").unwrap();
        setup.commit().unwrap();

        let mut a = storage.begin_pessimistic().unwrap();
        assert_eq!(a.get_for_update(b"k").unwrap(), Some(b"v1".to_vec()));

        let mut b = storage.begin().unwrap();
        let err = b.get_for_update(b"k").unwrap_err();
        assert_eq!(err.code, ERR_LOCK_WAIT_TIMEOUT);

        a.commit().unwrap();
        assert_eq!(b.get_for_update(b"k").unwrap(), Some(b"v1".to_vec()));
    }

    #[test]
    fn test_for_share_compatible_and_conflicts_for_update() {
        let storage = MemStorage::new();
        let mut setup = storage.begin().unwrap();
        setup.set(b"k", b"v1").unwrap();
        setup.commit().unwrap();

        let mut a = storage.begin_pessimistic().unwrap();
        assert_eq!(a.get_for_share(b"k").unwrap(), Some(b"v1".to_vec()));

        let mut b = storage.begin_pessimistic().unwrap();
        assert_eq!(b.get_for_share(b"k").unwrap(), Some(b"v1".to_vec()));

        let mut c = storage.begin().unwrap();
        let err = c.get_for_update(b"k").unwrap_err();
        assert_eq!(err.code, ERR_LOCK_WAIT_TIMEOUT);

        a.commit().unwrap();
        b.commit().unwrap();
        assert_eq!(c.get_for_update(b"k").unwrap(), Some(b"v1".to_vec()));
    }

    #[test]
    fn test_nowait_and_skip_locked() {
        let storage = MemStorage::new();
        let mut setup = storage.begin().unwrap();
        setup.set(b"k", b"v1").unwrap();
        setup.commit().unwrap();

        let mut a = storage.begin_pessimistic().unwrap();
        assert_eq!(a.get_for_update(b"k").unwrap(), Some(b"v1".to_vec()));

        let mut b = storage.begin().unwrap();
        let err = b
            .get_locked(b"k", RowLock::Exclusive, LockWait::Nowait)
            .unwrap_err();
        assert_eq!(err.code, ERR_LOCK_NOWAIT);
        assert_eq!(
            b.get_locked(b"k", RowLock::Exclusive, LockWait::SkipLocked)
                .unwrap(),
            None
        );
        a.commit().unwrap();
        assert_eq!(
            b.get_locked(b"k", RowLock::Exclusive, LockWait::Nowait)
                .unwrap(),
            Some(b"v1".to_vec())
        );
    }

    #[test]
    fn test_blocking_wait_wakes_on_commit() {
        let storage = MemStorage::new();
        let mut setup = storage.begin().unwrap();
        setup.set(b"k", b"v1").unwrap();
        setup.commit().unwrap();

        let mut a = storage.begin_pessimistic().unwrap();
        assert_eq!(a.get_for_update(b"k").unwrap(), Some(b"v1".to_vec()));
        let storage_b = storage.clone();
        let waiter = std::thread::spawn(move || {
            let mut b = storage_b.begin().unwrap();
            let value = b.get_for_update(b"k").unwrap();
            b.commit().unwrap();
            value
        });
        std::thread::sleep(Duration::from_millis(10));
        a.commit().unwrap();
        assert_eq!(waiter.join().expect("waiter"), Some(b"v1".to_vec()));
    }

    #[test]
    fn test_deadlock_detected() {
        let storage = MemStorage::new();
        let mut setup = storage.begin().unwrap();
        setup.set(b"k1", b"v1").unwrap();
        setup.set(b"k2", b"v2").unwrap();
        setup.commit().unwrap();

        let (go, wait) = std::sync::mpsc::channel::<()>();
        let storage_a = storage.clone();
        let a = std::thread::spawn(move || {
            let mut txn = storage_a.begin_pessimistic().unwrap();
            txn.get_for_update(b"k1").unwrap();
            wait.recv().unwrap();
            let result = txn.get_for_update(b"k2").map(|_| ());
            drop(txn);
            result
        });
        let storage_b = storage.clone();
        let b = std::thread::spawn(move || {
            let mut txn = storage_b.begin_pessimistic().unwrap();
            std::thread::sleep(Duration::from_millis(5));
            txn.get_for_update(b"k2").unwrap();
            go.send(()).unwrap();
            let result = txn.get_for_update(b"k1").map(|_| ());
            drop(txn);
            result
        });
        let ra = a.join().expect("a");
        let rb = b.join().expect("b");
        let deadlock = |r: &Result<()>| {
            r.as_ref()
                .err()
                .is_some_and(|e| e.code == ERR_LOCK_DEADLOCK)
        };
        assert!(
            deadlock(&ra) || deadlock(&rb),
            "expected a deadlock, got {ra:?} {rb:?}"
        );
    }

    #[test]
    fn test_shared_version_chain_snapshot_isolation() {
        let storage = MemStorage::new();
        let mut setup = storage.begin().unwrap();
        setup.set(b"a", b"v1").unwrap();
        setup.set(b"b", b"v1").unwrap();
        setup.set(b"c", b"v1").unwrap();
        setup.commit().unwrap();

        // Snapshot transaction starts before later commits/deletes.
        let mut snap = storage.begin().unwrap();
        assert_eq!(snap.get(b"a").unwrap(), Some(b"v1".to_vec()));

        let mut update = storage.begin().unwrap();
        update.set(b"a", b"v2").unwrap();
        update.delete(b"b").unwrap();
        update.set(b"d", b"new").unwrap();
        update.commit().unwrap();

        // The old snapshot still sees its begin-time view over the shared map.
        assert_eq!(snap.get(b"a").unwrap(), Some(b"v1".to_vec()));
        assert_eq!(snap.get(b"b").unwrap(), Some(b"v1".to_vec()));
        assert_eq!(snap.get(b"d").unwrap(), None);
        assert_eq!(
            snap.scan(b"", b"z").unwrap(),
            vec![
                (b"a".to_vec(), b"v1".to_vec()),
                (b"b".to_vec(), b"v1".to_vec()),
                (b"c".to_vec(), b"v1".to_vec()),
            ]
        );
        assert_eq!(
            snap.scan_first(b"", b"z").unwrap(),
            Some((b"a".to_vec(), b"v1".to_vec()))
        );

        // Own uncommitted writes overlay the snapshot; scan_snapshot ignores them.
        snap.set(b"e", b"own").unwrap();
        snap.delete(b"c").unwrap();
        assert_eq!(snap.get(b"e").unwrap(), Some(b"own".to_vec()));
        assert_eq!(snap.get(b"c").unwrap(), None);
        assert_eq!(
            snap.scan(b"", b"z").unwrap(),
            vec![
                (b"a".to_vec(), b"v1".to_vec()),
                (b"b".to_vec(), b"v1".to_vec()),
                (b"e".to_vec(), b"own".to_vec()),
            ]
        );
        assert_eq!(
            snap.scan_snapshot(b"", b"z").unwrap(),
            vec![
                (b"a".to_vec(), b"v1".to_vec()),
                (b"b".to_vec(), b"v1".to_vec()),
                (b"c".to_vec(), b"v1".to_vec()),
            ]
        );
    }

    #[test]
    fn test_refresh_snapshot_sees_new_commit() {
        let storage = MemStorage::new();
        let mut setup = storage.begin().unwrap();
        setup.set(b"k", b"v1").unwrap();
        setup.commit().unwrap();

        let mut txn = storage.begin().unwrap();
        assert_eq!(txn.get(b"k").unwrap(), Some(b"v1".to_vec()));

        let mut writer = storage.begin().unwrap();
        writer.set(b"k", b"v2").unwrap();
        writer.commit().unwrap();

        assert_eq!(txn.get(b"k").unwrap(), Some(b"v1".to_vec()));
        txn.refresh_snapshot().unwrap();
        assert_eq!(txn.get(b"k").unwrap(), Some(b"v2".to_vec()));
        assert_eq!(
            txn.scan(b"", b"z").unwrap(),
            vec![(b"k".to_vec(), b"v2".to_vec())]
        );
    }

    #[test]
    fn test_stale_read_after_delete_and_recreate() {
        let storage = MemStorage::new();
        let mut setup = storage.begin().unwrap();
        setup.set(b"k", b"v1").unwrap();
        setup.commit().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let between = now_millis();
        std::thread::sleep(std::time::Duration::from_millis(5));

        let mut del = storage.begin().unwrap();
        del.delete(b"k").unwrap();
        del.commit().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));

        let mut recreate = storage.begin().unwrap();
        recreate.set(b"k", b"v3").unwrap();
        recreate.commit().unwrap();

        let mut stale = storage.begin_stale_read(between).unwrap();
        assert_eq!(stale.get(b"k").unwrap(), Some(b"v1".to_vec()));
        assert_eq!(
            stale.scan(b"", b"z").unwrap(),
            vec![(b"k".to_vec(), b"v1".to_vec())]
        );
        let mut latest = storage.begin().unwrap();
        assert_eq!(latest.get(b"k").unwrap(), Some(b"v3".to_vec()));
    }

    #[test]
    fn test_savepoint_rollback_to() {
        let storage = MemStorage::new();
        let mut txn = storage.begin().unwrap();
        txn.set(b"k", b"v1").unwrap();
        txn.savepoint("sp1").unwrap();
        txn.set(b"k", b"v2").unwrap();
        txn.set(b"k2", b"x").unwrap();
        txn.rollback_to("sp1").unwrap();
        assert_eq!(txn.get(b"k").unwrap(), Some(b"v1".to_vec()));
        assert_eq!(txn.get(b"k2").unwrap(), None);
        txn.commit().unwrap();
        let mut read = storage.begin().unwrap();
        assert_eq!(read.get(b"k").unwrap(), Some(b"v1".to_vec()));
        assert_eq!(read.get(b"k2").unwrap(), None);
    }
}
