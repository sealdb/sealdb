// core path: handle PointGet + unique-index PointGet
// (TiDB pkg/executor/point_get.go).
// Completeness wave / not this feature: clustered PK beyond integer handle.
use crate::internal::exec::Executor;
use sealdb_domain::Domain;
use sealdb_errno::{ERR_NO_DB, ERR_NO_SUCH_TABLE, Error, Result};
use sealdb_kv::{LockWait, RowLock, TxnHandle};
use sealdb_parser::ast::TableName;
use sealdb_tablecodec::{
    decode_handle_from_row_key, decode_row, encode_index_key_collated, encode_row_key_with_handle,
};
use sealdb_types::Datum;
use sealdb_util::chunk::Chunk;
use std::sync::Arc;

pub struct PointGetExec {
    domain: Arc<Domain>,
    table: TableName,
    handle: Option<i64>,
    index: Option<String>,
    /// Key tuple: one value per index column.
    lookup: Option<Vec<Datum>>,
    /// `FROM t PARTITION (pN)` restricts the lookup to those partitions.
    partition_names: Vec<String>,
    current_db: String,
    txn: Arc<TxnHandle>,
    lock: RowLock,
    wait: LockWait,
    /// Project TiDB's `_tidb_rowid` (the heap table handle) as a hidden column.
    with_rowid: bool,
    schema: Vec<String>,
    row: Option<Vec<Datum>>,
    emitted: bool,
}

impl PointGetExec {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        domain: Arc<Domain>,
        table: TableName,
        handle: Option<i64>,
        index: Option<String>,
        lookup: Option<Vec<Datum>>,
        partition_names: Vec<String>,
        current_db: impl Into<String>,
        txn: Arc<TxnHandle>,
        lock: RowLock,
        wait: LockWait,
        with_rowid: bool,
    ) -> Self {
        Self {
            domain,
            table,
            handle,
            index,
            lookup,
            partition_names,
            current_db: current_db.into(),
            txn,
            lock,
            wait,
            with_rowid,
            schema: Vec::new(),
            row: None,
            emitted: false,
        }
    }
}

impl Executor for PointGetExec {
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
        // Point get reads the row directly, so it must register the table's
        // FLOAT / binary / charset columns just like the scan executors do
        // (`select * from t where pk = 1` still prints a FLOAT as float32).
        sealdb_expression::note_binary_columns_from_table(&info);
        sealdb_expression::note_float_columns_from_table(&info);
        sealdb_expression::note_column_charsets_from_table(&info);
        self.schema = info
            .columns
            .iter()
            .map(|c| c.name.o().to_string())
            .collect();
        // `PARTITION (pN)` narrows both the index-key scan and the row fetch.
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
        let scan_ids = if pinned.is_empty() {
            info.physical_ids()
        } else {
            pinned.clone()
        };
        let handle = if let Some(index_name) = &self.index {
            let index = info
                .indices
                .iter()
                .find(|idx| idx.name.o().eq_ignore_ascii_case(index_name))
                .cloned()
                .ok_or_else(|| Error::unsupported(format!("index {index_name}")))?;
            let lookup = self
                .lookup
                .clone()
                .ok_or_else(|| Error::unsupported("index point get without lookup"))?;
            self.txn.with_txn(|txn| {
                let key_values = info.index_key_values(&index, &lookup);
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
                        return decode_handle_from_row_key(&raw).map(Some);
                    }
                }
                Ok(None)
            })?
        } else {
            self.handle
        };
        let Some(handle) = handle else {
            self.row = None;
            return Ok(());
        };
        let physical_ids = if !pinned.is_empty() {
            pinned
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
        };
        let expose_rowid = self.with_rowid && !info.pk_is_handle;
        if expose_rowid {
            self.schema.push("\u{1}_tidb_rowid".to_string());
        }
        self.row = self.txn.with_txn(|txn| {
            for physical_id in physical_ids {
                let key = encode_row_key_with_handle(physical_id, handle);
                let raw = txn.get_locked(key.as_bytes(), self.lock, self.wait)?;
                if let Some(raw) = raw {
                    let decoded = decode_row(&raw, &info.col_field_types());
                    let mut row: Vec<Datum> = info
                        .columns
                        .iter()
                        .map(|col| {
                            decoded
                                .iter()
                                .find(|(id, _)| *id == col.id)
                                .map(|(_, v)| v.clone())
                                .unwrap_or(Datum::Null)
                        })
                        .collect();
                    if expose_rowid {
                        row.push(Datum::I64(handle));
                    }
                    return Ok(Some(row));
                }
            }
            Ok(None)
        })?;
        Ok(())
    }

    fn next(&mut self) -> Result<Option<Chunk>> {
        if self.emitted {
            return Ok(None);
        }
        self.emitted = true;
        let Some(row) = self.row.take() else {
            return Ok(None);
        };
        let mut chunk = Chunk::new(self.schema.len(), 1);
        chunk.append_row(row);
        Ok(Some(chunk))
    }

    fn close(&mut self) -> Result<()> {
        Ok(())
    }

    fn schema(&self) -> &[String] {
        &self.schema
    }
}
