// CREATE/DROP INDEX schema + UNIQUE INDEX uniqueness + in-place backfill.
// ALGORITHM/LOCK on CREATE INDEX are accepted and ignored.
// Completeness wave / not this feature: async job queue, concurrent ingest,
// invisible.
use crate::reorg::{INDEX_REORG_STATES, is_write_reorg};
use crate::table::resolve_name;
use sealdb_errno::{
    ERR_BAD_DB, ERR_CANT_DROP_FIELD_OR_KEY, ERR_DROP_INDEX_NEEDED_IN_FK, ERR_DUP_ENTRY,
    ERR_DUP_KEYNAME, ERR_INVALID_USE_OF_NULL, ERR_NO_SUCH_TABLE, ERR_TOO_MANY_KEYS,
    ERR_UNSUPPORTED_DDL_OPERATION, ERR_UNSUPPORTED_ON_CACHE_TABLE, Error, Result,
};
use sealdb_infoschema::InfoSchema;
use sealdb_kv::Storage;
use sealdb_meta::{IndexInfo, Mutator, TableInfo};
use sealdb_parser::ast::{CreateIndexStmt, DropIndexStmt, IndexDef, TableName};
use sealdb_tablecodec::{
    decode_handle_from_row_key, decode_row, encode_index_key_collated, encode_index_seek_key,
    encode_row_key_with_handle, gen_table_record_prefix, next_prefix,
};
use sealdb_types::Datum;
use sealdb_types::field_type::NOT_NULL_FLAG;

pub fn create_index(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &CreateIndexStmt,
    current_db: &str,
    storage: &dyn Storage,
) -> Result<()> {
    // TiDB refuses `CREATE INDEX` on a cached table (8242).
    let (schema, table) = resolve_name(&stmt.table, current_db)?;
    if is
        .table_by_name(&schema, &table)
        .is_some_and(|info| info.cached_table)
    {
        return Err(Error::new(
            ERR_UNSUPPORTED_ON_CACHE_TABLE,
            "'Create Index' is unsupported on cache tables.",
        ));
    }
    add_index(
        meta,
        is,
        &stmt.table,
        &IndexDef {
            name: stmt.name.clone(),
            columns: stmt.columns.clone(),
            unique: stmt.unique,
            comment: stmt.comment.clone(),
            primary: false,
            global: stmt.global,
            nonclustered: false,
            clustered: false,
            invisible: stmt.invisible,
            where_clause: stmt.where_clause.clone(),
            fulltext: false,
            anonymous: false,
            hypo: stmt.hypo,
        },
        stmt.if_not_exists,
        current_db,
        storage,
    )
}

pub fn drop_index(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &DropIndexStmt,
    current_db: &str,
    storage: &dyn Storage,
) -> Result<()> {
    remove_index(
        meta,
        is,
        &stmt.table,
        &stmt.name,
        stmt.if_exists,
        current_db,
        storage,
    )
}

pub fn add_index(
    meta: &mut Mutator,
    is: &InfoSchema,
    table: &TableName,
    index: &IndexDef,
    if_not_exists: bool,
    current_db: &str,
    storage: &dyn Storage,
) -> Result<()> {
    // TiDB allows `ADD INDEX `primary` (…)`: unlike CREATE TABLE, the reserved
    // name only collides with the PRIMARY KEY at DROP time (which is a no-op).
    let (schema, name) = resolve_name(table, current_db)?;
    let (db_id, mut info) = load_table(is, &schema, &name)?;
    // TiDB `getAnonymousIndex`: an unnamed index whose derived name is already
    // taken gets the next `_2`, `_3`, … suffix instead of a duplicate error.
    let mut index = index.clone();
    // TiDB `checkAddPrimaryKeyForNonclustered`: an added PRIMARY KEY is never
    // clustered (8200), and a table that already has one is 1068 regardless of
    // the key columns requested.
    if index.primary {
        if index.clustered {
            return Err(Error::new(
                sealdb_errno::ERR_UNSUPPORTED_DDL_OPERATION,
                "Adding clustered primary key is not supported. Please consider adding NONCLUSTERED primary key instead",
            ));
        }
        if info.indices.iter().any(|idx| idx.primary) || info.pk_is_clustered() {
            return Err(Error::new(
                sealdb_errno::ERR_MULTIPLE_PRI_KEY,
                "Multiple primary key defined",
            ));
        }
    }
    if index.anonymous {
        let base = index.name.clone();
        let mut candidate = base.clone();
        let mut serial = 2;
        while info
            .indices
            .iter()
            .any(|idx| idx.name.o().eq_ignore_ascii_case(&candidate))
        {
            candidate = format!("{base}_{serial}");
            serial += 1;
        }
        index.name = candidate;
    }
    // TiDB `validateCommentLength` for the index comment (1688).
    crate::create_table::validate_comment_length(
        sealdb_errno::ERR_TOO_LONG_INDEX_COMMENT,
        "index",
        &index.name,
        index.comment.as_deref(),
        1024,
    )?;
    // TiDB `checkGlobalIndex`: a GLOBAL index only makes sense on a partitioned
    // table (8200).
    if index.global && info.partition.is_none() {
        return Err(Error::new(
            sealdb_errno::ERR_UNSUPPORTED_DDL_OPERATION,
            "Unsupported Global Index on non-partitioned table",
        ));
    }
    // TiDB `checkPartialIndex` (8200): `_tidb_rowid` is not a user column, and
    // a partitioned table cannot carry an index predicate.
    if let Some(predicate) = &index.where_clause {
        if crate::create_table::references_identifier(predicate, "_tidb_rowid") {
            return Err(Error::new(
                sealdb_errno::ERR_UNSUPPORTED_DDL_OPERATION,
                "Unsupported add partial index: column name `_tidb_rowid` referenced in partial \
                 index condition is not found in table",
            ));
        }
        if info.partition.is_some() {
            return Err(Error::new(
                sealdb_errno::ERR_UNSUPPORTED_DDL_OPERATION,
                "Unsupported add partial index: partial index on partitioned table is not supported",
            ));
        }
    }
    if info
        .indices
        .iter()
        .any(|idx| idx.name.o().eq_ignore_ascii_case(&index.name))
    {
        if if_not_exists {
            sealdb_expression::note_message(
                ERR_DUP_KEYNAME,
                format!("Duplicate key name '{}'", index.name),
            );
            return Ok(());
        }
        // An unnamed expression index is called `expression_index`; a second
        // one renames to `expression_index_2` (`renameIndexes`) instead of
        // colliding with the first.
        if index.name.eq_ignore_ascii_case("expression_index") {
            let fresh = (2..)
                .map(|i| format!("expression_index_{i}"))
                .find(|candidate| {
                    !info
                        .indices
                        .iter()
                        .any(|idx| idx.name.o().eq_ignore_ascii_case(candidate))
                })
                .expect("unbounded index name candidates");
            let mut renamed = index.clone();
            renamed.name = fresh;
            return add_index(
                meta,
                is,
                table,
                &renamed,
                if_not_exists,
                current_db,
                storage,
            );
        }
        return Err(Error::new(
            ERR_DUP_KEYNAME,
            format!("Duplicate key name '{}'", index.name),
        ));
    }
    if info.indices.len() >= 64 {
        return Err(Error::new(
            ERR_TOO_MANY_KEYS,
            "Too many keys specified; max 64 keys allowed",
        ));
    }
    let (idx_cols, hidden) =
        crate::expr_index::resolve_index_parts(&info, &index.name, &index.columns, index.primary)?;
    // Expression parts add hidden VIRTUAL columns; rows written before this
    // index lack them, so they are backfilled before the index backfill runs.
    if !hidden.is_empty() {
        let old_types = info.col_field_types();
        let mut new_col_ids = Vec::with_capacity(hidden.len());
        for col in hidden {
            new_col_ids.push(col.id);
            info.columns.push(col);
            info.max_col_id = info.max_col_id.max(info.columns.last().unwrap().id);
        }
        crate::alter::backfill_generated_columns(storage, &info, &old_types, &new_col_ids)?;
    }
    // MySQL/TiDB: adding a PRIMARY KEY makes every key column NOT NULL. A row
    // that still holds NULL cannot satisfy the key (1138).
    if index.primary {
        for part in &idx_cols {
            let offset = part.offset as usize;
            let Some(col) = info.columns.get(offset) else {
                continue;
            };
            if col.field_type.flag & NOT_NULL_FLAG != 0 {
                continue;
            }
            if column_has_null(storage, &info, col.id)? {
                return Err(Error::new(
                    ERR_INVALID_USE_OF_NULL,
                    "Invalid use of NULL value",
                ));
            }
            info.columns[offset].field_type.flag |= NOT_NULL_FLAG;
        }
    }
    info.max_idx_id += 1;
    let mut built = IndexInfo::new(info.max_idx_id, index.name.clone(), info.name.o(), idx_cols)
        .with_flags(index.unique, index.primary)
        .with_global(index.global)
        .with_invisible(index.invisible)
        .with_where_clause(index.where_clause.clone())
        .with_comment(index.comment.clone())
        .with_hypo(index.hypo);
    // Push then validate so 8264 sees the new UNIQUE on a partitioned table.
    if built.unique || built.primary {
        info.indices.push(built.clone());
        if let Err(err) = crate::partition::validate_unique_indexes_cover_partition_key(&info) {
            info.indices.pop();
            return Err(err);
        }
        info.indices.pop();
    }
    if built.invisible {
        // TiDB `checkInvisibleIndexOnPK`: the new hidden UNIQUE may become the
        // implicit primary key when every key column is NOT NULL (3522).
        let mut probe = info.clone();
        probe.indices.push(built.clone());
        crate::alter::check_invisible_primary_key(&probe)?;
    }
    for state in INDEX_REORG_STATES {
        built.state = state;
        if is_write_reorg(state) {
            backfill_index(storage, &info, &built)?;
        }
        if let Some(existing) = info.indices.iter_mut().find(|idx| idx.id == built.id) {
            existing.state = state;
        } else {
            info.indices.push(built.clone());
        }
        meta.update_table(db_id, &info)?;
        meta.gen_schema_version()?;
    }
    if built.hypo {
        sealdb_meta::remember_hypo_index(&schema, &name, &built);
    }
    Ok(())
}

fn index_covers_columns(index: &IndexInfo, cols: &[String]) -> bool {
    index.columns.len() >= cols.len()
        && index
            .columns
            .iter()
            .zip(cols.iter())
            .all(|(index_col, col)| index_col.name.o().eq_ignore_ascii_case(col))
}

fn fk_covered_after_drop(info: &TableInfo, cols: &[String], remaining: &[IndexInfo]) -> bool {
    if remaining.iter().any(|idx| index_covers_columns(idx, cols)) {
        return true;
    }
    // A single-column integer PRIMARY KEY is the row handle and needs no
    // separate secondary index entry.
    if info.pk_is_handle && cols.len() == 1 {
        if let Some(col) = info
            .columns
            .iter()
            .find(|c| c.name.o().eq_ignore_ascii_case(&cols[0]))
        {
            return info.indices.iter().any(|idx| {
                idx.primary && idx.columns.len() == 1 && idx.columns[0].offset == col.offset
            });
        }
    }
    false
}

fn index_needed_by_fk(
    is: &InfoSchema,
    schema: &str,
    info: &TableInfo,
    removed: &IndexInfo,
    remaining: &[IndexInfo],
) -> bool {
    // Child side: this table's own foreign keys.
    for fk in &info.foreign_keys {
        if fk.invalid || !index_covers_columns(removed, &fk.cols) {
            continue;
        }
        if !fk_covered_after_drop(info, &fk.cols, remaining) {
            return true;
        }
    }
    // Parent side: every foreign key in any schema that references this table.
    for db in is.all_schemas() {
        let db_name = db.name.o().to_string();
        for child in is.schema_tables(&db_name) {
            for fk in &child.foreign_keys {
                if fk.invalid || !fk.ref_table.eq_ignore_ascii_case(info.name.o()) {
                    continue;
                }
                if !crate::create_table::fk_ref_schema(&db_name, fk).eq_ignore_ascii_case(schema) {
                    continue;
                }
                let ref_cols: Vec<String> = if fk.ref_cols.is_empty() {
                    info.indices
                        .iter()
                        .find(|idx| idx.primary)
                        .map(|idx| idx.columns.iter().map(|c| c.name.o().to_string()).collect())
                        .unwrap_or_default()
                } else {
                    fk.ref_cols.clone()
                };
                if !index_covers_columns(removed, &ref_cols) {
                    continue;
                }
                if !fk_covered_after_drop(info, &ref_cols, remaining) {
                    return true;
                }
            }
        }
    }
    false
}

pub fn remove_index(
    meta: &mut Mutator,
    is: &InfoSchema,
    table: &TableName,
    index_name: &str,
    if_exists: bool,
    current_db: &str,
    storage: &dyn Storage,
) -> Result<()> {
    let (schema, name) = resolve_name(table, current_db)?;
    let (db_id, mut info) = load_table(is, &schema, &name)?;
    // `DROP PRIMARY KEY` / `DROP INDEX `primary`` always targets the PRIMARY
    // key, never a secondary index that happens to share the name.
    if index_name.eq_ignore_ascii_case("primary") {
        if info.pk_is_clustered() {
            return Err(Error::new(
                ERR_UNSUPPORTED_DDL_OPERATION,
                "Unsupported drop primary key when the table is using clustered index",
            ));
        }
        if !info.indices.iter().any(|idx| idx.primary) {
            return Err(Error::new(
                ERR_CANT_DROP_FIELD_OR_KEY,
                "Can't DROP 'PRIMARY'; check that column/key exists",
            ));
        }
    }
    let Some(pos) = info.indices.iter().position(|idx| {
        idx.name.o().eq_ignore_ascii_case(index_name)
            && (!index_name.eq_ignore_ascii_case("primary") || idx.primary)
    }) else {
        if if_exists {
            return Ok(());
        }
        return Err(Error::new(
            ERR_CANT_DROP_FIELD_OR_KEY,
            format!("index {index_name} doesn't exist"),
        ));
    };
    let idx_id = info.indices[pos].id;
    // TiDB `checkOperateDropIndexUseByForeignKey`: an index (or the clustered
    // integer handle) backing a foreign key on either side cannot be dropped
    // while the constraint exists (1553).
    let removed = info.indices[pos].clone();
    let remaining: Vec<IndexInfo> = info
        .indices
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != pos)
        .map(|(_, idx)| idx.clone())
        .collect();
    if index_needed_by_fk(is, &schema, &info, &removed, &remaining) {
        return Err(Error::new(
            ERR_DROP_INDEX_NEEDED_IN_FK,
            format!(
                "Cannot drop index '{}': needed in a foreign key constraint",
                removed.name.o()
            ),
        ));
    }
    // Dropping a visible index may hand the implicit primary key role to a
    // hidden UNIQUE index over NOT NULL columns (3522).
    let mut probe = info.clone();
    probe.indices.remove(pos);
    crate::alter::check_invisible_primary_key(&probe)?;
    drop_index_keys(storage, &info, idx_id)?;
    let removed = info.indices.remove(pos);
    // An expression key part is backed by a hidden generated column owned by
    // this index; dropping the index drops the column so the name can be
    // reused (`DROP INDEX expr_idx` then `ADD UNIQUE expr_idx((a+1))`).
    let hidden: Vec<String> = removed
        .columns
        .iter()
        .filter(|part| {
            info.columns
                .iter()
                .any(|col| col.hidden && col.name.o().eq_ignore_ascii_case(part.name.o()))
        })
        .map(|part| part.name.o().to_string())
        .collect();
    if !hidden.is_empty() {
        info.columns.retain(|col| {
            !hidden
                .iter()
                .any(|name| col.name.o().eq_ignore_ascii_case(name))
        });
        crate::alter::recompute_column_offsets(&mut info);
    }
    meta.update_table(db_id, &info)?;
    meta.gen_schema_version()?;
    if removed.hypo {
        sealdb_meta::forget_hypo_index(&schema, &name, removed.name.o());
    }
    Ok(())
}

fn load_table(is: &InfoSchema, schema: &str, table: &str) -> Result<(i64, TableInfo)> {
    let db = is
        .schema_by_name(schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
    let info = is.table_by_name(schema, table).cloned().ok_or_else(|| {
        Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        )
    })?;
    Ok((db.id, info))
}

/// True when any stored row of `info` holds NULL in `column_id`.
fn column_has_null(storage: &dyn Storage, info: &TableInfo, column_id: i64) -> Result<bool> {
    let mut txn = storage.begin()?;
    let types = info.col_field_types();
    for physical_id in info.physical_ids() {
        let start = gen_table_record_prefix(physical_id);
        let end = next_prefix(start.as_bytes());
        for (_, raw) in txn.scan(start.as_bytes(), &end)? {
            let decoded = decode_row(&raw, &types);
            if decoded
                .iter()
                .any(|(id, value)| *id == column_id && matches!(value, Datum::Null))
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(crate) fn backfill_index(
    storage: &dyn Storage,
    info: &TableInfo,
    index: &IndexInfo,
) -> Result<()> {
    let mut txn = storage.begin()?;
    for physical_id in info.physical_ids() {
        let start = gen_table_record_prefix(physical_id);
        let end = next_prefix(start.as_bytes());
        let pairs = txn.scan(start.as_bytes(), &end)?;
        for (key, raw) in pairs {
            let handle = decode_handle_from_row_key(&key)?;
            let decoded = decode_row(&raw, &info.col_field_types());
            let values: Vec<Datum> = info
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
            // Partial index: only rows satisfying the predicate are indexed.
            if let Some(text) = &index.where_clause {
                let names: Vec<String> = info
                    .columns
                    .iter()
                    .map(|col| col.name.o().to_string())
                    .collect();
                if !sealdb_expression::eval_where_text(text, &names, &values) {
                    continue;
                }
            }
            let idx_vals: Vec<Datum> = index
                .columns
                .iter()
                .map(|col| {
                    values
                        .get(col.offset as usize)
                        .cloned()
                        .unwrap_or(Datum::Null)
                })
                .collect();
            // Unique indexes omit the handle from the key; a second row with the
            // same indexed values is 1062 even during write-reorg backfill.
            let key_vals = info.index_key_values(index, &idx_vals);
            let ikey = encode_index_key_collated(
                physical_id,
                index.id,
                &key_vals,
                handle,
                index.unique,
                &info.index_collations(index),
            );
            if index.unique && txn.get(ikey.as_bytes())?.is_some() {
                let entry = idx_vals
                    .iter()
                    .map(Datum::display)
                    .collect::<Vec<_>>()
                    .join("-");
                return Err(Error::new(
                    ERR_DUP_ENTRY,
                    format!(
                        "Duplicate entry '{entry}' for key '{}.{}'",
                        info.name.o(),
                        index.name.o()
                    ),
                ));
            }
            txn.set(
                ikey.as_bytes(),
                encode_row_key_with_handle(physical_id, handle).as_bytes(),
            )?;
        }
    }
    txn.commit()
}

/// `ADMIN RECOVER INDEX table index`: re-add index entries that are missing
/// from the storage layer. Returns TiDB's `(ADDED_COUNT, SCAN_COUNT)` pair —
/// the number of entries written and the number of table rows scanned.
pub fn recover_index(
    storage: &dyn Storage,
    info: &TableInfo,
    index: &IndexInfo,
) -> Result<(i64, i64)> {
    let mut added = 0i64;
    let mut scanned = 0i64;
    let mut txn = storage.begin()?;
    for physical_id in info.physical_ids() {
        let start = gen_table_record_prefix(physical_id);
        let end = next_prefix(start.as_bytes());
        let pairs = txn.scan(start.as_bytes(), &end)?;
        for (key, raw) in pairs {
            let handle = decode_handle_from_row_key(&key)?;
            let decoded = decode_row(&raw, &info.col_field_types());
            let values: Vec<Datum> = info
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
            scanned += 1;
            // Partial index: only rows satisfying the predicate are indexed.
            if let Some(text) = &index.where_clause {
                let names: Vec<String> = info
                    .columns
                    .iter()
                    .map(|col| col.name.o().to_string())
                    .collect();
                if !sealdb_expression::eval_where_text(text, &names, &values) {
                    continue;
                }
            }
            let idx_vals: Vec<Datum> = index
                .columns
                .iter()
                .map(|col| {
                    values
                        .get(col.offset as usize)
                        .cloned()
                        .unwrap_or(Datum::Null)
                })
                .collect();
            let key_vals = info.index_key_values(index, &idx_vals);
            let ikey = encode_index_key_collated(
                physical_id,
                index.id,
                &key_vals,
                handle,
                index.unique,
                &info.index_collations(index),
            );
            // An entry already in place (including a unique key held by another
            // row) is left untouched; recovery only fills the gaps.
            if txn.get(ikey.as_bytes())?.is_some() {
                continue;
            }
            txn.set(
                ikey.as_bytes(),
                encode_row_key_with_handle(physical_id, handle).as_bytes(),
            )?;
            added += 1;
        }
    }
    txn.commit()?;
    Ok((added, scanned))
}

/// `ADMIN CHECK INDEX <t> <idx> (lo, hi), …`: TiDB reports the rows whose row
/// handle falls in one of the half-open `[lo, hi)` ranges, so a mismatch found
/// by the check can be inspected. Output columns are the index columns followed
/// by the handle, ordered by index key.
pub fn check_index_ranges(
    storage: &dyn Storage,
    info: &TableInfo,
    index: &IndexInfo,
    ranges: &[(i64, i64)],
) -> Result<Vec<Vec<Datum>>> {
    fn cmp_key(left: &Datum, right: &Datum) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (left, right) {
            (Datum::Null, Datum::Null) => Ordering::Equal,
            (Datum::Null, _) => Ordering::Less,
            (_, Datum::Null) => Ordering::Greater,
            (Datum::I64(a), Datum::I64(b)) => a.cmp(b),
            (Datum::U64(a), Datum::U64(b)) => a.cmp(b),
            (Datum::I64(a), Datum::U64(b)) => (*a as i128).cmp(&(*b as i128)),
            (Datum::U64(a), Datum::I64(b)) => (*a as i128).cmp(&(*b as i128)),
            (a, b) => a.display().cmp(&b.display()),
        }
    }
    let column_names: Vec<String> = info
        .columns
        .iter()
        .map(|col| col.name.o().to_string())
        .collect();
    let mut rows = Vec::new();
    let mut txn = storage.begin()?;
    for physical_id in info.physical_ids() {
        let start = gen_table_record_prefix(physical_id);
        let end = next_prefix(start.as_bytes());
        for (key, raw) in txn.scan(start.as_bytes(), &end)? {
            let Ok(handle) = decode_handle_from_row_key(&key) else {
                continue;
            };
            if !ranges.iter().any(|(lo, hi)| handle >= *lo && handle < *hi) {
                continue;
            }
            let decoded = decode_row(&raw, &info.col_field_types());
            let values: Vec<Datum> = info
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
            // Partial indexes only hold the rows that satisfy their predicate.
            if let Some(text) = &index.where_clause
                && !sealdb_expression::eval_where_text(text, &column_names, &values)
            {
                continue;
            }
            let mut row: Vec<Datum> = index
                .columns
                .iter()
                .map(|col| {
                    values
                        .get(col.offset as usize)
                        .cloned()
                        .unwrap_or(Datum::Null)
                })
                .collect();
            row.push(Datum::I64(handle));
            rows.push(row);
        }
    }
    rows.sort_by(|left, right| {
        left.iter()
            .zip(right.iter())
            .map(|(a, b)| cmp_key(a, b))
            .find(|ordering| *ordering != std::cmp::Ordering::Equal)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(rows)
}

pub(crate) fn drop_index_keys(storage: &dyn Storage, info: &TableInfo, idx_id: i64) -> Result<()> {
    let mut txn = storage.begin()?;
    for physical_id in info.physical_ids() {
        let start = encode_index_seek_key(physical_id, idx_id, &[]);
        let end = next_prefix(start.as_bytes());
        let pairs = txn.scan(start.as_bytes(), &end)?;
        for (key, _) in pairs {
            txn.delete(&key)?;
        }
    }
    txn.commit()
}
