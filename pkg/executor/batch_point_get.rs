// BatchPointGet (TiDB pkg/executor/batch_point_get.go).
// Completeness wave / not this feature: coprocessor batch get, lock wait.
use crate::internal::exec::Executor;
use sealdb_domain::Domain;
use sealdb_errno::{ERR_NO_DB, ERR_NO_SUCH_TABLE, Error, Result};
use sealdb_kv::{LockWait, RowLock, TxnHandle};
use sealdb_meta::TableInfo;
use sealdb_parser::ast::TableName;
use sealdb_tablecodec::{
    decode_handle_from_row_key, decode_row, encode_index_key_collated, encode_row_key_with_handle,
};
use sealdb_types::Datum;
use sealdb_util::chunk::Chunk;
use std::sync::Arc;

pub struct BatchPointGetExec {
    domain: Arc<Domain>,
    table: TableName,
    index: Option<String>,
    /// Key tuples: one value per index column (row handle for a handle get).
    lookups: Vec<Vec<Datum>>,
    /// `FROM t PARTITION (pN)` restricts the lookup to those partitions.
    partition_names: Vec<String>,
    current_db: String,
    txn: Arc<TxnHandle>,
    lock: RowLock,
    wait: LockWait,
    /// Project TiDB's `_tidb_rowid` (the heap table handle) as a hidden column.
    with_rowid: bool,
    schema: Vec<String>,
    rows: Vec<Vec<Datum>>,
    emitted: bool,
    /// `ORDER BY` the key descending. Keys are always sorted on `open` (one
    /// batch get walks keys in key order, which also de-duplicates `IN`), so
    /// the plan's `keep order` flag needs no state here.
    desc: bool,
}

impl BatchPointGetExec {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        domain: Arc<Domain>,
        table: TableName,
        index: Option<String>,
        lookups: Vec<Vec<Datum>>,
        partition_names: Vec<String>,
        current_db: impl Into<String>,
        txn: Arc<TxnHandle>,
        lock: RowLock,
        wait: LockWait,
        with_rowid: bool,
        desc: bool,
    ) -> Self {
        Self {
            domain,
            table,
            index,
            lookups,
            partition_names,
            current_db: current_db.into(),
            txn,
            lock,
            wait,
            with_rowid,
            schema: Vec::new(),
            rows: Vec::new(),
            emitted: false,
            desc,
        }
    }
}

impl Executor for BatchPointGetExec {
    fn open(&mut self) -> Result<()> {
        let (schema, name) = self.table.qualified(&self.current_db);
        if schema.is_empty() {
            return Err(Error::new(ERR_NO_DB, "No database selected"));
        }
        let is = self.domain.infoschema();
        let info = crate::table_info_for_ref(&is, &self.table, &self.current_db)
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    ERR_NO_SUCH_TABLE,
                    format!("Table '{schema}.{name}' doesn't exist"),
                )
            })?;
        // Batch point get bypasses the scan executors, so register the table's
        // FLOAT / binary / charset columns here as well.
        sealdb_expression::note_binary_columns_from_table(&info);
        sealdb_expression::note_float_columns_from_table(&info);
        sealdb_expression::note_column_charsets_from_table(&info);
        self.schema = info
            .columns
            .iter()
            .map(|c| c.name.o().to_string())
            .collect();
        let expose_rowid = self.with_rowid && !info.pk_is_handle;
        if expose_rowid {
            self.schema.push("\u{1}_tidb_rowid".to_string());
        }
        let pinned: Vec<i64> = info
            .partition
            .as_ref()
            .filter(|_| !self.partition_names.is_empty())
            .map(|part| {
                part.definitions
                    .iter()
                    .filter(|def| {
                        self.partition_names
                            .iter()
                            .any(|name| name.eq_ignore_ascii_case(def.name.o()))
                    })
                    .map(|def| def.id)
                    .collect()
            })
            .unwrap_or_default();
        let scan_ids: Vec<i64> = if pinned.is_empty() {
            info.physical_ids()
        } else {
            pinned.clone()
        };
        let mut lookups = self.lookups.clone();
        // TiDB sorts the batch keys before touching the store (one batch get
        // walks keys in key order), which is what makes `keep order:true` on
        // the plan sound and also de-duplicates repeated IN entries.
        lookups.sort_by(|a, b| compare_tuples(a, b));
        lookups.dedup_by(|a, b| compare_tuples(a, b) == std::cmp::Ordering::Equal);
        let handles = if let Some(index_name) = &self.index {
            let index = info
                .indices
                .iter()
                .find(|idx| idx.name.o().eq_ignore_ascii_case(index_name))
                .cloned()
                .ok_or_else(|| Error::unsupported(format!("index {index_name}")))?;
            self.txn.with_txn(|txn| {
                let mut handles = Vec::new();
                for lookup in &lookups {
                    let key_values = info.index_key_values(&index, lookup);
                    for physical_id in scan_ids.iter().copied() {
                        let key = encode_index_key_collated(
                            physical_id,
                            index.id,
                            &key_values,
                            0,
                            true,
                            &info.index_collations(&index),
                        );
                        let raw = txn.get_locked(key.as_bytes(), self.lock, self.wait)?;
                        if let Some(raw) = raw {
                            handles.push(decode_handle_from_row_key(&raw)?);
                            break;
                        }
                    }
                }
                Ok(handles)
            })?
        } else {
            lookups
                .iter()
                .filter_map(|lookup| lookup.first())
                .filter_map(|value| match value {
                    Datum::I64(handle) => Some(*handle),
                    Datum::U64(handle) => Some(*handle as i64),
                    _ => None,
                })
                .collect()
        };
        // Rows follow the (sorted, de-duplicated) key order. A handle get must
        // not re-sort the handles: an unsigned key above i64::MAX maps to a
        // negative handle and the signed order would break the key order that
        // `keep order:true` promises (the planner keeps the Sort instead).
        let mut handles = handles;
        if self.desc {
            handles.reverse();
        }
        let mut handle_rows = self.txn.with_txn(|txn| {
            if self.lock == RowLock::None {
                get_rows_batch(txn, &info, &handles, &pinned)
            } else {
                let mut rows = Vec::new();
                for handle in handles {
                    if let Some(row) = get_row(txn, &info, handle, &pinned, self.lock, self.wait)? {
                        rows.push((handle, row));
                    }
                }
                Ok(rows)
            }
        })?;
        if expose_rowid {
            for (handle, row) in &mut handle_rows {
                row.push(Datum::I64(*handle));
            }
        }
        self.rows = handle_rows.into_iter().map(|(_, row)| row).collect();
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

fn physical_ids_for_handle(info: &TableInfo, handle: i64, pinned: &[i64]) -> Vec<i64> {
    if !pinned.is_empty() {
        pinned.to_vec()
    } else if info.partition.as_ref().is_some_and(|p| {
        p.column()
            .eq_ignore_ascii_case(info.columns.first().map(|c| c.name.o()).unwrap_or(""))
    }) {
        match info.locate_partition(&Datum::I64(handle)) {
            Ok(id) => vec![id],
            Err(_) => Vec::new(),
        }
    } else {
        info.physical_ids()
    }
}

fn decode_table_row(info: &TableInfo, raw: &[u8]) -> Vec<Datum> {
    let decoded = decode_row(raw, &info.col_field_types());
    info.columns
        .iter()
        .map(|col| {
            decoded
                .iter()
                .find(|(id, _)| *id == col.id)
                .map(|(_, v)| v.clone())
                .unwrap_or(Datum::Null)
        })
        .collect()
}

fn get_row(
    txn: &mut dyn sealdb_kv::Transaction,
    info: &TableInfo,
    handle: i64,
    pinned: &[i64],
    lock: RowLock,
    wait: LockWait,
) -> Result<Option<Vec<Datum>>> {
    for physical_id in physical_ids_for_handle(info, handle, pinned) {
        let key = encode_row_key_with_handle(physical_id, handle);
        let raw = txn.get_locked(key.as_bytes(), lock, wait)?;
        if let Some(raw) = raw {
            return Ok(Some(decode_table_row(info, &raw)));
        }
    }
    Ok(None)
}

/// Key-tuple order for the batch key sort: column by column, NULLs first like
/// TiDB's encoded-index-key comparison.
fn compare_tuples(a: &[Datum], b: &[Datum]) -> std::cmp::Ordering {
    for (left, right) in a.iter().zip(b.iter()) {
        let ord = left.compare(right);
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    a.len().cmp(&b.len())
}

/// Unlocked BatchPointGet: one `batch_get` RPC (or Mem loop) for all row keys.
fn get_rows_batch(
    txn: &mut dyn sealdb_kv::Transaction,
    info: &TableInfo,
    handles: &[i64],
    pinned: &[i64],
) -> Result<Vec<(i64, Vec<Datum>)>> {
    let mut handle_keys: Vec<(i64, Vec<Vec<u8>>)> = Vec::with_capacity(handles.len());
    let mut all_keys = Vec::new();
    for &handle in handles {
        let keys: Vec<Vec<u8>> = physical_ids_for_handle(info, handle, pinned)
            .into_iter()
            .map(|physical_id| {
                encode_row_key_with_handle(physical_id, handle)
                    .as_bytes()
                    .to_vec()
            })
            .collect();
        all_keys.extend(keys.iter().cloned());
        handle_keys.push((handle, keys));
    }
    let pairs = txn.batch_get(&all_keys)?;
    let by_key: std::collections::HashMap<Vec<u8>, Vec<u8>> = pairs.into_iter().collect();
    let mut rows = Vec::new();
    for (handle, keys) in handle_keys {
        for key in keys {
            if let Some(raw) = by_key.get(&key) {
                rows.push((handle, decode_table_row(info, raw)));
                break;
            }
        }
    }
    Ok(rows)
}
