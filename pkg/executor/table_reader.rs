// FOR UPDATE uses exclusive lock; FOR SHARE uses shared lock.
// NOWAIT returns 3572; SKIP LOCKED omits locked rows; Block waits
// until release or SEALDB_LOCK_WAIT_MS. Completeness wave / not this
// feature: WAIT N, OF table list.
use crate::coprocessor::filter_rows;
use crate::internal::exec::Executor;
use sealdb_domain::Domain;
use sealdb_errno::{ERR_NO_DB, ERR_NO_SUCH_TABLE, Error, Result};
use sealdb_kv::{LockWait, RowLock, TxnHandle};
use sealdb_meta::TableInfo;
use sealdb_parser::ast::{ByItem, ExprNode, TableName};
use sealdb_tablecodec::{
    decode_handle_from_row_key, decode_row, encode_index_values, encode_row_key,
    gen_table_record_prefix, next_prefix,
};
use sealdb_types::Datum;
use sealdb_util::chunk::Chunk;
use std::sync::Arc;

pub struct TableReaderExec {
    domain: Arc<Domain>,
    table: TableName,
    current_db: String,
    txn: Arc<TxnHandle>,
    lock: RowLock,
    wait: LockWait,
    partitions: Vec<i64>,
    pushed: Option<ExprNode>,
    /// Project TiDB's `_tidb_rowid` (the heap table handle) as an extra column.
    with_rowid: bool,
    /// ORDER BY items for a multi-range keep-order scan that must merge the
    /// range groups in the query's requested order.
    order_by: Vec<ByItem>,
    /// Pushed coprocessor `Limit` count (EXPLAIN-only `data_limit` when safe).
    pushed_limit: Option<u64>,
    schema: Vec<String>,
    rows: Vec<Vec<Datum>>,
    emitted: bool,
}

impl TableReaderExec {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        domain: Arc<Domain>,
        table: TableName,
        current_db: impl Into<String>,
        txn: Arc<TxnHandle>,
        lock: RowLock,
        wait: LockWait,
        partitions: Vec<i64>,
        pushed: Option<ExprNode>,
        with_rowid: bool,
    ) -> Self {
        Self {
            domain,
            table,
            current_db: current_db.into(),
            txn,
            lock,
            wait,
            partitions,
            pushed,
            with_rowid,
            order_by: Vec::new(),
            pushed_limit: None,
            schema: Vec::new(),
            rows: Vec::new(),
            emitted: false,
        }
    }

    pub fn with_order_by(mut self, order_by: Vec<ByItem>) -> Self {
        self.order_by = order_by;
        self
    }

    pub fn with_pushed_limit(mut self, limit: Option<u64>) -> Self {
        self.pushed_limit = limit;
        self
    }
}

impl Executor for TableReaderExec {
    fn open(&mut self) -> Result<()> {
        // Recursive working set, or a sibling CTE already materialized this stmt.
        // Prefer physical/resolve name so `FROM cte AS m` still hits working `cte`.
        let cte_key = self.table.resolve_name();
        if let Some((schema, rows)) = crate::cte::lookup_cte_rows(cte_key) {
            self.schema = schema;
            self.rows = filter_rows(rows, &self.schema, self.pushed.as_ref(), None)?;
            return Ok(());
        }
        let (schema, name) = self.table.qualified(&self.current_db);
        if schema.is_empty() {
            return Err(Error::new(ERR_NO_DB, "No database selected"));
        }
        let is = self.domain.infoschema();
        let info = is.table_by_name(&schema, &name).cloned().ok_or_else(|| {
            Error::new(
                ERR_NO_SUCH_TABLE,
                format!("Table '{schema}.{name}' doesn't exist"),
            )
        })?;
        check_isolation_read_engine(&schema, &name)?;
        sealdb_expression::note_binary_columns_from_table(&info);
        sealdb_expression::note_float_columns_from_table(&info);
        sealdb_expression::note_column_charsets_from_table(&info);
        self.schema = info
            .columns
            .iter()
            .map(|c| {
                // Hidden expression-index columns keep their place in the row
                // layout but never reach a client (`\u{1}` marks them hidden,
                // see `ExecutorBuilder::run`).
                if c.hidden {
                    format!("\u{1}{}", c.name.o())
                } else {
                    c.name.o().to_string()
                }
            })
            .collect();
        // Empty partitions + pushed filter = dynamic prune at execute.
        let physical = if !self.partitions.is_empty() {
            self.partitions.clone()
        } else if let Some(filter) = self.pushed.as_ref() {
            sealdb_planner::core::prune_partitions(&info, Some(filter))
        } else {
            info.physical_ids()
        };
        let scanned = if self.table.tablesample_regions {
            scan_table_sampled(&self.txn, &self.domain, &info, &physical)?
        } else {
            scan_table_filtered_limit(
                &self.txn,
                &info,
                self.lock,
                self.wait,
                &physical,
                self.pushed.as_ref(),
                self.pushed_limit,
            )?
        };
        let scanned_rows = scanned.len();
        // Heap tables expose the row handle as `_tidb_rowid` when referenced.
        // The hidden column must be in the schema *before* the pushed filter runs:
        // a `_tidb_rowid` conjunct (`BETWEEN …`) is evaluated here with the handle
        // appended to each row, since the cop layer cannot see the pseudo column.
        let expose_rowid = self.with_rowid && !info.pk_is_handle;
        if expose_rowid {
            self.schema.push("\u{1}_tidb_rowid".to_string());
        }
        self.rows = filter_rows(
            scanned
                .into_iter()
                .map(|row| {
                    if expose_rowid {
                        let mut values = row.values;
                        values.push(Datum::I64(row.handle));
                        values
                    } else {
                        row.values
                    }
                })
                .collect(),
            &self.schema,
            self.pushed.as_ref(),
            Some(&info),
        )?;
        if !self.order_by.is_empty() {
            crate::sortexec::sort::sort_rows_by(
                &mut self.rows,
                &self.order_by,
                &self.schema,
                |row: &Vec<Datum>| row.as_slice(),
            );
        }
        // `EXPLAIN ANALYZE` reports the rows a `TableFullScan` read from
        // storage, which is not the row count that reaches its parent.
        // Record under the SQL alias as well: a self join scans one table under
        // several names and the plan labels each scan with its alias.
        sealdb_planner::core::explain::record_scan_stats(&name, scanned_rows, self.rows.len());
        if self.table.name != name {
            sealdb_planner::core::explain::record_scan_stats(
                &self.table.name,
                scanned_rows,
                self.rows.len(),
            );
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

/// One table row plus the handle / physical table id used to rewrite KV keys.
#[derive(Clone)]
pub(crate) struct ScannedRow {
    pub handle: i64,
    pub physical_id: i64,
    pub values: Vec<Datum>,
}

pub(crate) fn scan_table(
    handle: &TxnHandle,
    info: &TableInfo,
    lock: RowLock,
    wait: LockWait,
    physical_ids: &[i64],
) -> Result<Vec<ScannedRow>> {
    scan_table_filtered(handle, info, lock, wait, physical_ids, None)
}

/// Every row of `info` as plain column values, read straight from storage.
///
/// The session uses it to refresh the optimizer blacklists
/// (`mysql.opt_rule_blacklist` / `mysql.expr_pushdown_blacklist`) without
/// building a plan — a plan build would need the blacklist it is loading.
pub fn scan_all_rows(handle: &TxnHandle, info: &TableInfo) -> Result<Vec<Vec<Datum>>> {
    // A partitioned table stores rows under its physical partition ids, so the
    // scan has to name them (a bare table id would read nothing).
    let physical = sealdb_planner::core::prune_partitions(info, None);
    Ok(
        scan_table(handle, info, RowLock::None, LockWait::Block, &physical)?
            .into_iter()
            .map(|row| row.values)
            .collect(),
    )
}

/// Like [`scan_table`], with the coprocessor selection fed into the scan so
/// row locking only covers rows the query actually returns (TiDB
/// `SelectLockExec` sits above the `Selection`).
pub(crate) fn scan_table_filtered(
    handle: &TxnHandle,
    info: &TableInfo,
    lock: RowLock,
    wait: LockWait,
    physical_ids: &[i64],
    filter: Option<&ExprNode>,
) -> Result<Vec<ScannedRow>> {
    scan_table_filtered_limit(handle, info, lock, wait, physical_ids, filter, None)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_table_filtered_limit(
    handle: &TxnHandle,
    info: &TableInfo,
    lock: RowLock,
    wait: LockWait,
    physical_ids: &[i64],
    filter: Option<&ExprNode>,
    limit: Option<u64>,
) -> Result<Vec<ScannedRow>> {
    handle
        .with_txn(|txn| scan_table_in_txn_limit(txn, info, lock, wait, physical_ids, filter, limit))
}

/// [`scan_table_filtered`] against an already-borrowed transaction, so a caller
/// that holds the txn handle (e.g. an INSERT writing its rows) can read
/// without re-locking it.
pub(crate) fn scan_table_in_txn(
    txn: &mut dyn sealdb_kv::Transaction,
    info: &TableInfo,
    lock: RowLock,
    wait: LockWait,
    physical_ids: &[i64],
    filter: Option<&ExprNode>,
) -> Result<Vec<ScannedRow>> {
    scan_table_in_txn_limit(txn, info, lock, wait, physical_ids, filter, None)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_table_in_txn_limit(
    txn: &mut dyn sealdb_kv::Transaction,
    info: &TableInfo,
    lock: RowLock,
    wait: LockWait,
    physical_ids: &[i64],
    filter: Option<&ExprNode>,
    limit: Option<u64>,
) -> Result<Vec<ScannedRow>> {
    {
        // Rejected distributed modes fail loudly even if this scan must stay local.
        crate::cop_client::ensure_remote_mode_supported()?;
        let mut rows = Vec::new();
        // Remote Cop RPC reads a committed snapshot at this transaction's TSO;
        // only use it for read-only table scans whose row handle is stored in
        // the row itself (clustered PK), otherwise keep the local scan path
        // that reads the transaction's pending write overlay and real handles.
        let start_ts = txn.start_timestamp().unwrap_or(0);
        let remote_allowed = lock == RowLock::None
            && txn.dirty_keys().is_empty()
            && (info.pk_is_handle || info.common_handle);
        for physical_id in physical_ids {
            // DistSQL / Cop scheduling: Region-split tipb TableScan tasks, then
            // remote TiKV Coprocessor RPC or local KV execute.
            let pushed = filter.and_then(|f| crate::cop_client::encode_pushed_selection(info, f));
            let exact = pushed.as_ref().is_none_or(|p| p.exact);
            let pushed_selection = pushed.map(|p| p.selection);
            // A relaxed (superset) selection may pass extra rows for the root
            // Selection to discard, so a pushed LIMIT would truncate too early.
            let effective_limit = if filter.is_none() || (pushed_selection.is_some() && exact) {
                limit
            } else {
                None
            };
            let tasks = crate::cop_client::build_table_cop_tasks(
                info,
                *physical_id,
                start_ts,
                pushed_selection,
                effective_limit,
            )?;
            let remote = if remote_allowed {
                crate::cop_client::try_execute_cop_tasks_remote(info, *physical_id, &tasks)?
            } else {
                None
            };
            if let Some(remote) = remote {
                rows.extend(remote);
            } else {
                rows.extend(crate::cop_client::execute_cop_tasks_locally(
                    txn,
                    info,
                    *physical_id,
                    &tasks,
                    lock,
                    wait,
                    filter,
                )?);
            }
        }
        // A clustered (common) handle orders rows by the PRIMARY KEY values;
        // our KV layout stores them under an integer row handle, so sort here
        // to match TiDB's clustered scan order.
        if info.common_handle
            && let Some(pk) = info.indices.iter().find(|idx| idx.primary)
        {
            let offsets: Vec<usize> = pk.columns.iter().map(|c| c.offset as usize).collect();
            rows.sort_by(|a, b| {
                for &offset in &offsets {
                    let (Some(left), Some(right)) = (a.values.get(offset), b.values.get(offset))
                    else {
                        continue;
                    };
                    let ord = sealdb_expression::datum_sql_cmp(left, right)
                        .unwrap_or(std::cmp::Ordering::Equal);
                    if ord != std::cmp::Ordering::Equal {
                        return ord;
                    }
                }
                std::cmp::Ordering::Equal
            });
        }
        Ok(rows)
    }
}

/// TiDB `TABLESAMPLE REGIONS()`: read committed rows only (ignoring this
/// transaction's pending writes) and keep the first row of every region.
/// Region boundaries come from the split keys recorded by `SPLIT TABLE`.
fn scan_table_sampled(
    handle: &TxnHandle,
    domain: &Domain,
    info: &TableInfo,
    physical_ids: &[i64],
) -> Result<Vec<ScannedRow>> {
    handle.with_txn(|txn| scan_table_sampled_in_txn(txn, domain, info, physical_ids))
}

fn scan_table_sampled_in_txn(
    txn: &mut dyn sealdb_kv::Transaction,
    domain: &Domain,
    info: &TableInfo,
    physical_ids: &[i64],
) -> Result<Vec<ScannedRow>> {
    let boundaries: Vec<Vec<u8>> = domain.split_boundaries().iter().cloned().collect();
    let mut sampled = Vec::new();
    for &physical_id in physical_ids {
        let prefix = gen_table_record_prefix(physical_id).into_bytes();
        let end = next_prefix(&prefix);
        let mut pairs = txn.scan_snapshot(&prefix, &end)?;
        if pairs.is_empty() {
            continue;
        }
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
        let decoded = decode_scanned_rows(pairs.clone(), info, physical_id)?;
        // Clustered (common-handle) rows are keyed in TiDB by their PK values,
        // which is also how their split keys are encoded; use that logical key
        // so region membership matches the planner's split points.
        let entries: Vec<(Vec<u8>, ScannedRow)> = if info.common_handle {
            let pk_offsets: Vec<usize> = info
                .indices
                .iter()
                .find(|idx| idx.primary)
                .map(|idx| idx.columns.iter().map(|c| c.offset as usize).collect())
                .unwrap_or_default();
            let mut entries: Vec<_> = pairs
                .iter()
                .zip(decoded)
                .map(|(pair, row)| {
                    let pk_values: Vec<Datum> = pk_offsets
                        .iter()
                        .filter_map(|&off| row.values.get(off).cloned())
                        .collect();
                    let key = if pk_values.len() == pk_offsets.len() {
                        encode_row_key(physical_id, &encode_index_values(&pk_values)).into_bytes()
                    } else {
                        pair.0.clone()
                    };
                    (key, row)
                })
                .collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            entries
        } else {
            let mut entries: Vec<(Vec<u8>, ScannedRow)> = pairs
                .into_iter()
                .zip(decoded)
                .map(|(pair, row)| (pair.0, row))
                .collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            entries
        };
        let mut cuts: Vec<Vec<u8>> = vec![prefix.clone()];
        for boundary in &boundaries {
            if boundary.starts_with(&prefix)
                && boundary.as_slice() > prefix.as_slice()
                && boundary.as_slice() < end.as_slice()
            {
                cuts.push(boundary.clone());
            }
        }
        cuts.sort();
        cuts.dedup();
        let mut idx = 0usize;
        for r in 0..cuts.len() {
            let region_start = cuts[r].as_slice();
            let region_end = if r + 1 < cuts.len() {
                cuts[r + 1].as_slice()
            } else {
                end.as_slice()
            };
            while idx < entries.len() && entries[idx].0.as_slice() < region_start {
                idx += 1;
            }
            if idx < entries.len() && entries[idx].0.as_slice() < region_end {
                sampled.push(entries[idx].1.clone());
                idx += 1;
            }
        }
    }
    Ok(sampled)
}

pub(crate) fn decode_scanned_rows(
    pairs: Vec<(Vec<u8>, Vec<u8>)>,
    info: &TableInfo,
    physical_id: i64,
) -> Result<Vec<ScannedRow>> {
    pairs
        .into_iter()
        .map(|(key, raw)| {
            let decoded = decode_row(&raw, &info.col_field_types());
            Ok(ScannedRow {
                handle: decode_handle_from_row_key(&key)?,
                physical_id,
                values: info
                    .columns
                    .iter()
                    .map(|col| {
                        decoded
                            .iter()
                            .find(|(id, _)| *id == col.id)
                            .map(|(_, v)| v.clone())
                            .unwrap_or(Datum::Null)
                    })
                    .collect(),
            })
        })
        .collect()
}

/// TiDB rejects scanning a normal stored table when the session's
/// `tidb_isolation_read_engines` has no engine capable of serving it (only
/// TiKV is valid for ordinary tables in this build). System schemas are
/// satisfied by TiDB itself and remain readable.
pub(crate) fn check_isolation_read_engine(schema: &str, table: &str) -> Result<()> {
    if matches!(
        schema.to_ascii_lowercase().as_str(),
        "mysql" | "information_schema" | "performance_schema" | "metrics_schema" | "sys"
    ) {
        return Ok(());
    }
    let Some(value) = sealdb_infoschema::infoschema::thread_session_variables()
        .into_iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("tidb_isolation_read_engines"))
        .map(|(_, value)| value)
    else {
        return Ok(());
    };
    let has_tikv = value
        .split(',')
        .any(|engine| engine.trim().eq_ignore_ascii_case("tikv"));
    if !has_tikv {
        return Err(Error::new(
            1815,
            format!(
                "Internal : No access path for table '{table}' is found with 'tidb_isolation_read_engines' = '{value}', valid values can be 'tikv'."
            ),
        ));
    }
    Ok(())
}
