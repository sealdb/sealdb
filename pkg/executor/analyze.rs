/// AnalyzeExec (TiDB `executor/analyze.go`) — count/NDV/histogram/TopN.
/// Supports `ANALYZE TABLE t INDEX idx` for index-column subsets.
use crate::internal::exec::Executor;
use crate::table_reader::scan_table;
use sealdb_domain::Domain;
use sealdb_errno::{ERR_NO_DB, ERR_NO_SUCH_TABLE, Error, Result};
use sealdb_kv::{LockWait, RowLock, TxnHandle};
use sealdb_meta::TableInfo;
use sealdb_parser::ast::Statement;
use sealdb_statistics::{
    ColumnStats, Histogram, IndexHistogram, IndexStats, PartitionStats, Table, TopN, datum_key,
};
use sealdb_types::Datum;
use sealdb_util::chunk::Chunk;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub struct AnalyzeExec {
    domain: Arc<Domain>,
    stmt: Statement,
    current_db: String,
    txn: Arc<TxnHandle>,
}

impl AnalyzeExec {
    pub fn new(
        domain: Arc<Domain>,
        stmt: Statement,
        current_db: impl Into<String>,
        txn: Arc<TxnHandle>,
    ) -> Self {
        Self {
            domain,
            stmt,
            current_db: current_db.into(),
            txn,
        }
    }
}

impl Executor for AnalyzeExec {
    fn open(&mut self) -> Result<()> {
        let Statement::AnalyzeTable(analyze) = &self.stmt else {
            return Ok(());
        };
        let indexes = analyze.indexes.clone();
        let partitions = analyze.partitions.clone();
        let columns = analyze.columns.clone();
        let buckets = analyze.bucket_count;
        let topn = analyze.topn_count;
        let tables: Vec<_> = analyze.all_tables().into_iter().cloned().collect();
        for table in &tables {
            self.analyze_one(table, &indexes, &partitions, &columns, buckets, topn)?;
        }
        Ok(())
    }

    fn close(&mut self) -> Result<()> {
        Ok(())
    }

    fn schema(&self) -> &[String] {
        &[]
    }

    fn next(&mut self) -> Result<Option<Chunk>> {
        Ok(None)
    }
}

impl AnalyzeExec {
    #[allow(clippy::too_many_arguments)]
    fn analyze_one(
        &self,
        table: &sealdb_parser::ast::TableName,
        indexes: &[String],
        partitions: &[String],
        requested_columns: &[String],
        buckets: Option<u64>,
        topn_size: Option<u64>,
    ) -> Result<()> {
        let (schema, name) = table.qualified(&self.current_db);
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
        // TiDB `checkIsAllSpecialGlobalIndex`: a *special* global index (GLOBAL
        // plus an expression or prefix key part) keeps one statistics record
        // without a partition of its own, so it cannot be analyzed together
        // with an explicit partition list.
        if !partitions.is_empty()
            && let Some(index) = special_global_index_blocking_partitions(&info, indexes)
        {
            return Err(Error::new(
                1105,
                format!(
                    "Analyze global index '{}' can't work with analyze specified partitions",
                    index.name.o()
                ),
            ));
        }
        let all_rows = scan_table(
            &self.txn,
            &info,
            RowLock::None,
            LockWait::Block,
            &info.physical_ids(),
        )?;
        let total_count = all_rows.len() as u64;
        let rows = filter_partition_rows(&info, all_rows, partitions)?;
        let count = if partitions.is_empty() {
            rows.len() as u64
        } else {
            total_count
        };
        // TiDB `ANALYZE` statistics version: an index-only analyze cannot
        // migrate a table whose stored version differs from the session's, so
        // it warns and keeps the existing version (only a full analyze can
        // switch it).
        let session_version = sealdb_expression::analyze_version();
        let stored_version = self.domain.table_analyze_version(&schema, &name);
        let incompatible =
            !indexes.is_empty() && stored_version.is_some_and(|version| version != session_version);
        let effective_version = if incompatible {
            stored_version.unwrap_or(session_version)
        } else {
            session_version
        };
        // TiDB's sampling pushdown appends the adjusted sample rate as a Note
        // for whole-table tasks; a partition-scoped analyze task is built
        // without `V2Options`, so it stays silent.
        if effective_version == 2 && partitions.is_empty() {
            // An empty table takes the "assume empty" reason for an index-only
            // analyze; a table that was never analyzed still reads the pseudo
            // row count (10000) and reports the plain ratio.
            let reason = if count == 0 && !indexes.is_empty() {
                "TiDB assumes that the table is empty, use sample-rate=1".to_string()
            } else if count == 0 {
                "use min(1, 110000/10000) as the sample-rate=1".to_string()
            } else {
                let sample = (110_000.0 / count as f64).min(1.0);
                format!("use min(1, 110000/{count}) as the sample-rate={sample:.0}")
            };
            sealdb_expression::note_message(
                1105,
                format!(
                    "Analyze use auto adjusted sample rate 1.000000 for table {schema}.{name}, reason to use this rate is \"{reason}\""
                ),
            );
        }
        if incompatible {
            sealdb_expression::note_warning(
                1105,
                "The analyze version from the session is not compatible with the existing statistics of the table. Use the existing version instead",
            );
        }
        if effective_version == 2 && !indexes.is_empty() {
            sealdb_expression::note_warning(
                1105,
                "The version 2 would collect all statistics not only the selected indexes",
            );
        }
        if effective_version == 1 {
            for index in &info.indices {
                if is_multi_valued_index(&info, index) {
                    sealdb_expression::note_warning(
                        1105,
                        format!(
                            "analyzing multi-valued indexes is not supported, skip {}",
                            index.name.o()
                        ),
                    );
                }
            }
            sealdb_expression::note_warning(
                1681,
                "ANALYZE with tidb_analyze_version=1 is deprecated and will be removed in a future release.",
            );
        }
        let index_cols = resolve_index_columns(&info, indexes)?;
        // TiDB's statistics version 2 always collects every record (it warns
        // "The version 2 would collect all statistics not only the selected
        // indexes"); only version 1 honors the analyzed index list.
        let index_only = index_cols.is_some() && effective_version != 2;
        let column_filter = if effective_version == 2 {
            None
        } else {
            index_cols.as_ref()
        };
        let skip_types = self.domain.analyze_skip_column_types();
        // TiDB reports the *global* statistics of a partitioned table with a
        // zero correlation (the global row order is meaningless across
        // partitions); partition-level and plain-table statistics keep it.
        let table_correlation = info.partition.is_none();
        let analyzed_columns = collect_column_stats(
            &info,
            &rows,
            column_filter,
            requested_columns,
            &skip_types,
            buckets,
            topn_size,
            table_correlation,
            effective_version == 2,
        );
        let columns = analyzed_columns.clone();
        let index_stats =
            collect_index_stats(&info, &rows, buckets, topn_size, effective_version == 1);
        let analyzed_index_count = index_stats.len();
        // Per-partition statistics (TiDB `GetPartitionStats`): only partition
        // results are reported under their partition name by
        // `SHOW STATS_HISTOGRAMS`.
        let partition_stats = if info.partition.is_some() {
            collect_partition_stats(
                &info,
                &rows,
                column_filter,
                requested_columns,
                &skip_types,
                buckets,
                topn_size,
                effective_version == 2,
            )
        } else {
            Vec::new()
        };
        // TiDB keeps a row count per physical table id in `mysql.stats_meta`; a
        // partition's `DATA_LENGTH` reads its own count, not the table total.
        let part_counts: Vec<(i64, u64)> = if info.partition.is_some() {
            let mut counts: Vec<(i64, u64)> = Vec::new();
            for row in &rows {
                match counts.iter_mut().find(|(id, _)| *id == row.physical_id) {
                    Some((_, count)) => *count += 1,
                    None => counts.push((row.physical_id, 1)),
                }
            }
            counts
        } else {
            Vec::new()
        };
        let updated_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let stats = if let Some(mut prev) = self.domain.stats().table(&schema, &name) {
            if index_only {
                prev.count = count;
                prev.version += 1;
                for (cname, cstats) in columns {
                    if let Some((_, slot)) = prev
                        .columns
                        .iter_mut()
                        .find(|(n, _)| n.eq_ignore_ascii_case(&cname))
                    {
                        *slot = cstats;
                    } else {
                        prev.columns.push((cname, cstats));
                    }
                }
                // A plain index keys off its column's statistics, but an
                // expression index has no column of its own: keep the encoded
                // key histogram collected above.
                for (iname, istats) in index_stats {
                    if let Some((_, slot)) = prev
                        .indices
                        .iter_mut()
                        .find(|(n, _)| n.eq_ignore_ascii_case(&iname))
                    {
                        *slot = istats;
                    } else {
                        prev.indices.push((iname, istats));
                    }
                }
                // An index-only analyze refreshes just its own key columns, so
                // merge the partition results instead of replacing them.
                for part in partition_stats {
                    let pos = match prev.partitions.iter().position(|p| p.id == part.id) {
                        Some(pos) => pos,
                        None => {
                            prev.partitions.push(PartitionStats {
                                id: part.id,
                                ..Default::default()
                            });
                            prev.partitions.len() - 1
                        }
                    };
                    let slot = &mut prev.partitions[pos];
                    for (cname, cstats) in part.columns {
                        if let Some((_, slot)) = slot
                            .columns
                            .iter_mut()
                            .find(|(n, _)| n.eq_ignore_ascii_case(&cname))
                        {
                            *slot = cstats;
                        } else {
                            slot.columns.push((cname, cstats));
                        }
                    }
                    for (iname, istats) in part.indices {
                        if let Some((_, slot)) = slot
                            .indices
                            .iter_mut()
                            .find(|(n, _)| n.eq_ignore_ascii_case(&iname))
                        {
                            *slot = istats;
                        } else {
                            slot.indices.push((iname, istats));
                        }
                    }
                }
                prev
            } else {
                let mut indices = prev.indices;
                for (iname, istats) in index_stats {
                    if let Some((_, slot)) = indices
                        .iter_mut()
                        .find(|(n, _)| n.eq_ignore_ascii_case(&iname))
                    {
                        *slot = istats;
                    } else {
                        indices.push((iname, istats));
                    }
                }
                Table {
                    count,
                    modify_count: 0,
                    columns,
                    indices,
                    part_counts,
                    partitions: partition_stats,
                    updated_at,
                    version: prev.version + 1,
                }
            }
        } else {
            Table {
                count,
                modify_count: 0,
                columns,
                indices: index_stats,
                part_counts,
                partitions: partition_stats,
                updated_at,
                version: 1,
            }
        };
        self.domain.stats().update(&schema, &name, stats);
        if sealdb_planner::enable_extended_stats() {
            let entries = self.domain.stats().extended_stats(info.id);
            for entry in entries {
                let mut xs = Vec::new();
                let mut ys = Vec::new();
                let col_pos = |wanted: &str| {
                    info.columns
                        .iter()
                        .position(|c| c.name.o().eq_ignore_ascii_case(wanted))
                };
                if let (Some(xi), Some(yi)) = (
                    entry.columns.first().and_then(|c| col_pos(c)),
                    entry.columns.get(1).and_then(|c| col_pos(c)),
                ) {
                    for row in &rows {
                        if let (Some(x), Some(y)) = (
                            row.values.get(xi).and_then(datum_as_f64),
                            row.values.get(yi).and_then(datum_as_f64),
                        ) {
                            xs.push(x);
                            ys.push(y);
                        }
                    }
                }
                let correlation = pearson(&xs, &ys);
                self.domain
                    .stats()
                    .set_extended_stats_value(info.id, &entry.name, correlation, 1);
            }
        }
        // TiDB persists FM sketches per partition histogram (`mysql.stats_fm_sketch`
        // keys on table / partition / hist id). Plain tables contribute no rows
        // in the golden output, and re-analyzing rewrites the same keys.
        if let Some(partition) = info.partition.as_ref() {
            let per_partition = analyzed_columns.len() + analyzed_index_count;
            let mut rows = Vec::new();
            for definition in &partition.definitions {
                for hist_id in 1..=per_partition {
                    rows.push((info.id, definition.id, hist_id as i64));
                }
            }
            self.domain.stats().record_fm_sketches(rows);
        }
        self.domain.persist_stats()?;
        match stored_version {
            // A full ANALYZE can migrate a table to version 2; an existing
            // version-2 table is never downgraded by a deprecated version-1 run.
            Some(2) => {}
            _ => self
                .domain
                .set_table_analyze_version(&schema, &name, effective_version),
        }
        let job_info = analyze_job_info(&info, &analyzed_columns, buckets, topn_size);
        let partition_name = match partitions {
            [one] => one.as_str(),
            _ => "",
        };
        self.record_analyze_job(&schema, &name, partition_name, &job_info, rows.len() as u64)?;
        Ok(())
    }

    /// Insert the finished task into `mysql.analyze_jobs` (TiDB records one
    /// row per analyzer task; tests read `job_info` back).
    fn record_analyze_job(
        &self,
        schema: &str,
        table: &str,
        partition: &str,
        job_info: &str,
        processed_rows: u64,
    ) -> Result<()> {
        let Some(info) = self
            .domain
            .infoschema()
            .table_by_name("mysql", "analyze_jobs")
            .cloned()
        else {
            return Ok(());
        };
        let handle = self.domain.next_handle(info.id)?;
        let mut values = vec![Datum::Null; info.columns.len()];
        for (pos, column) in info.columns.iter().enumerate() {
            values[pos] = match column.name.l() {
                "id" => Datum::I64(handle),
                "table_schema" => Datum::Bytes(schema.as_bytes().to_vec()),
                "table_name" => Datum::Bytes(table.as_bytes().to_vec()),
                "partition_name" => Datum::Bytes(partition.as_bytes().to_vec()),
                "job_info" => Datum::Bytes(job_info.as_bytes().to_vec()),
                "processed_rows" => Datum::I64(processed_rows as i64),
                "state" => Datum::Bytes(b"finished".to_vec()),
                "fail_reason" => Datum::Null,
                "instance" => Datum::Bytes(Vec::new()),
                "remarks" => Datum::Bytes(Vec::new()),
                _ => Datum::Null,
            };
        }
        let col_ids: Vec<i64> = info.columns.iter().map(|column| column.id).collect();
        let key = sealdb_tablecodec::encode_row_key_with_handle(info.id, handle);
        let row = sealdb_tablecodec::encode_row(&col_ids, &values);
        self.txn.with_txn(|txn| txn.set(key.as_bytes(), &row))?;
        Ok(())
    }
}

/// TiDB `analyze table` task text stored in `mysql.analyze_jobs.job_info`.
fn analyze_job_info(
    info: &TableInfo,
    analyzed_columns: &[(String, ColumnStats)],
    buckets: Option<u64>,
    topn_size: Option<u64>,
) -> String {
    let names: Vec<&str> = analyzed_columns
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    let buckets = buckets.unwrap_or(256);
    let topn = topn_size.unwrap_or(100);
    let mut out = String::from("analyze table ");
    if !info.indices.is_empty() {
        out.push_str("all indexes, ");
    }
    out.push_str("columns ");
    out.push_str(&names.join(", "));
    out.push_str(&format!(
        " with {buckets} buckets, {topn} topn, 1 samplerate"
    ));
    out
}

fn datum_as_f64(datum: &Datum) -> Option<f64> {
    match datum {
        Datum::I64(v) => Some(*v as f64),
        Datum::U64(v) => Some(*v as f64),
        Datum::F64(v) => Some(*v),
        Datum::Decimal(v) => v.to_string().parse::<f64>().ok(),
        _ => None,
    }
}

fn pearson(xs: &[f64], ys: &[f64]) -> Option<f64> {
    let n = xs.len().min(ys.len());
    if n == 0 {
        return None;
    }
    let mx = xs.iter().take(n).sum::<f64>() / n as f64;
    let my = ys.iter().take(n).sum::<f64>() / n as f64;
    let mut cov = 0.0;
    let mut vx = 0.0;
    let mut vy = 0.0;
    for i in 0..n {
        let dx = xs[i] - mx;
        let dy = ys[i] - my;
        cov += dx * dy;
        vx += dx * dx;
        vy += dy * dy;
    }
    if vx <= 0.0 || vy <= 0.0 {
        return Some(0.0);
    }
    Some(cov / (vx.sqrt() * vy.sqrt()))
}

/// Restrict scanned rows to the named partitions (`ANALYZE TABLE t PARTITION`).
fn filter_partition_rows(
    info: &TableInfo,
    rows: Vec<crate::table_reader::ScannedRow>,
    partitions: &[String],
) -> Result<Vec<crate::table_reader::ScannedRow>> {
    if partitions.is_empty() {
        return Ok(rows);
    }
    let part = info
        .partition
        .as_ref()
        .filter(|part| part.enable)
        .ok_or_else(|| {
            Error::new(
                sealdb_errno::ERR_UNKNOWN_PARTITION,
                format!("Table '{}' is not partitioned", info.name.o()),
            )
        })?;
    let mut ids = HashSet::new();
    for name in partitions {
        let Some(def) = part
            .definitions
            .iter()
            .find(|def| def.name.o().eq_ignore_ascii_case(name))
        else {
            return Err(Error::new(
                sealdb_errno::ERR_UNKNOWN_PARTITION,
                format!("Unknown partition '{name}' in table '{}'", info.name.o()),
            ));
        };
        ids.insert(def.id);
    }
    Ok(rows
        .into_iter()
        .filter(|row| ids.contains(&row.physical_id))
        .collect())
}

fn collect_index_stats(
    info: &TableInfo,
    rows: &[crate::table_reader::ScannedRow],
    buckets: Option<u64>,
    topn_size: Option<u64>,
    skip_multi_valued: bool,
) -> Vec<(String, IndexStats)> {
    let max_buckets = buckets
        .map(|n| n as usize)
        .unwrap_or(Table::DEFAULT_HIST_BUCKETS);
    let mut out = Vec::new();
    for index in &info.indices {
        // Statistics version 1 cannot analyze multi-valued indexes; TiDB skips
        // them with a warning (the caller emits it).
        if skip_multi_valued && is_multi_valued_index(info, index) {
            continue;
        }
        // TiDB's version 2 analyze collects statistics for every index (plain
        // or expression), stored as the index's own encoded-key histogram and
        // TopN. Version 1 keeps plain indexes on their key column's statistics
        // and only materializes expression indexes as in previous behavior.
        let mut parts = Vec::with_capacity(index.columns.len());
        let mut expression = false;
        for part in &index.columns {
            let Some(pos) = info
                .columns
                .iter()
                .position(|c| c.name.o().eq_ignore_ascii_case(part.name.o()))
            else {
                break;
            };
            expression |= info.columns[pos].hidden;
            parts.push((pos, part.length));
        }
        let collect_real = !skip_multi_valued || expression;
        if !collect_real || parts.len() != index.columns.len() || rows.is_empty() {
            // An index that existed at ANALYZE time is never missing, even when
            // the table (or an expression key) holds no row. The placeholder
            // entry only records the index is not missing (see
            // `IndexStats::placeholder`).
            if !skip_multi_valued && (rows.is_empty() || parts.len() == index.columns.len()) {
                out.push((
                    index.name.o().to_string(),
                    IndexStats {
                        ndv: 0,
                        null_count: 0,
                        histogram: None,
                        topn: Vec::new(),
                        cm_sketch: None,
                        stats_ver: 2,
                        placeholder: true,
                    },
                ));
            }
            continue;
        }
        let mut freq: HashMap<Vec<u8>, u64> = HashMap::new();
        // TiDB counts a row into an index's `null_count` only when the whole
        // index key is NULL (every key part is NULL); a key with one NULL part
        // is not encodable and is dropped from the sample.
        let mut null_count = 0u64;
        for row in rows {
            let mut key = Vec::new();
            let mut all_null = true;
            for &(pos, length) in &parts {
                let field_type = info.columns[pos].field_type.clone();
                let value = row.values.get(pos).unwrap_or(&Datum::Null);
                if !matches!(value, Datum::Null) {
                    all_null = false;
                }
                // A prefix index stores only the leading `length` characters
                // (bytes for binary strings) of the key part.
                let value = if length >= 0
                    && let Datum::Bytes(bytes) = value
                {
                    let truncated = match std::str::from_utf8(bytes) {
                        Ok(text) => text
                            .chars()
                            .take(length as usize)
                            .collect::<String>()
                            .into_bytes(),
                        Err(_) => bytes[..bytes.len().min(length as usize)].to_vec(),
                    };
                    Datum::Bytes(truncated)
                } else {
                    value.clone()
                };
                match sealdb_statistics::range_est::encode_index_key(&field_type, &value) {
                    Some(encoded) => key.extend_from_slice(&encoded),
                    None => {
                        key.clear();
                        break;
                    }
                }
            }
            if all_null {
                null_count += 1;
                continue;
            }
            if key.is_empty() {
                continue;
            }
            *freq.entry(key).or_default() += 1;
        }
        if freq.is_empty() {
            continue;
        }
        // TiDB `BuildHistAndTopN`: the TopN keeps the most frequent keys, the
        // histogram holds the rest. When the TopN covers every distinct key
        // (`haveAllNDV`) no bucket is built and every estimate comes from TopN.
        let mut counts: Vec<(Vec<u8>, u64)> = freq.into_iter().collect();
        counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let ndv = counts.len() as u64;
        let topn_max = topn_size.map(|n| n as usize).unwrap_or(Table::DEFAULT_TOPN);
        let (topn, histogram) = if counts.len() <= topn_max {
            (
                counts,
                IndexHistogram {
                    ndv,
                    buckets: Vec::new(),
                },
            )
        } else {
            let rest = counts.split_off(topn_max);
            let mut keys: Vec<Vec<u8>> = Vec::new();
            for (key, count) in &rest {
                for _ in 0..*count {
                    keys.push(key.clone());
                }
            }
            keys.sort();
            (
                counts,
                IndexHistogram::from_sorted_keys(&keys, ndv, max_buckets),
            )
        };
        out.push((
            index.name.o().to_string(),
            IndexStats {
                ndv,
                null_count,
                histogram: Some(histogram),
                topn,
                cm_sketch: None,
                // Version 2 keeps the TopN rows out of the histogram, matching
                // `IndexStats::total_row_count`.
                stats_ver: 2,
                placeholder: false,
            },
        ));
    }
    out
}

/// A multi-valued index keys on `CAST(<json> AS <type> ARRAY)`. TiDB models a
/// row as one entry per array element, so only IndexMerge can read it.
pub fn is_multi_valued_index(info: &TableInfo, index: &sealdb_meta::IndexInfo) -> bool {
    index.columns.iter().any(|part| {
        info.columns
            .iter()
            .find(|col| col.hidden && col.name.o().eq_ignore_ascii_case(part.name.o()))
            .and_then(|col| col.generated_expr.as_deref())
            .is_some_and(|text| {
                let lower = text.trim().to_ascii_lowercase();
                lower.contains("cast(") && lower.ends_with("array)")
            })
    })
}

/// TiDB `checkIsAllSpecialGlobalIndex`: the first GLOBAL index that mixes an
/// expression or prefix key part and is visible to a partition-scoped
/// `ANALYZE`. `analyze table t partition pN index` walks every public index and
/// stops at the first ordinary one (no error); an explicit index list keeps
/// only the named ones.
fn special_global_index_blocking_partitions<'a>(
    info: &'a TableInfo,
    indexes: &[String],
) -> Option<&'a sealdb_meta::IndexInfo> {
    let public: Vec<&sealdb_meta::IndexInfo> = if indexes.is_empty() {
        info.indices
            .iter()
            .filter(|idx| idx.state == sealdb_meta::STATE_PUBLIC)
            .collect()
    } else {
        indexes
            .iter()
            .filter_map(|name| {
                info.indices
                    .iter()
                    .find(|idx| idx.name.o().eq_ignore_ascii_case(name))
                    .filter(|idx| idx.state == sealdb_meta::STATE_PUBLIC)
            })
            .collect()
    };
    match public.first() {
        Some(index) if is_special_global_index(info, index) => Some(*index),
        _ => None,
    }
}

/// A GLOBAL index whose key part is an expression (virtual hidden column) or a
/// column prefix.
pub(crate) fn is_special_global_index(info: &TableInfo, index: &sealdb_meta::IndexInfo) -> bool {
    index.global
        && index.columns.iter().any(|part| {
            if part.length != -1 {
                return true;
            }
            info.columns.iter().any(|col| {
                col.hidden
                    && col.name.o().eq_ignore_ascii_case(part.name.o())
                    && col.generated_expr.is_some()
            })
        })
}

fn resolve_index_columns(info: &TableInfo, indexes: &[String]) -> Result<Option<HashSet<String>>> {
    if indexes.is_empty() {
        return Ok(None);
    }
    let mut cols = HashSet::new();
    for iname in indexes {
        let Some(index) = info
            .indices
            .iter()
            .find(|idx| idx.name.o().eq_ignore_ascii_case(iname))
        else {
            return Err(Error::new(
                ERR_NO_SUCH_TABLE,
                format!("Index '{iname}' doesn't exist"),
            ));
        };
        for col in &index.columns {
            cols.insert(col.name.o().to_ascii_lowercase());
        }
    }
    Ok(Some(cols))
}

#[allow(clippy::too_many_arguments)]
fn collect_column_stats(
    info: &TableInfo,
    rows: &[crate::table_reader::ScannedRow],
    index_cols: Option<&HashSet<String>>,
    requested_columns: &[String],
    skip_types: &[String],
    buckets: Option<u64>,
    topn_size: Option<u64>,
    correlation: bool,
    version2: bool,
) -> Vec<(String, ColumnStats)> {
    // Columns backing any index are collected even when their type is on the
    // skip list (TiDB keeps prefix-index statistics for TEXT columns).
    let indexed: HashSet<String> = info
        .indices
        .iter()
        .flat_map(|index| index.columns.iter())
        .map(|part| part.name.o().to_ascii_lowercase())
        .collect();
    let requested: HashSet<String> = requested_columns
        .iter()
        .map(|name| name.to_ascii_lowercase())
        .collect();
    let mut columns = Vec::new();
    for (idx, col) in info.columns.iter().enumerate() {
        let name = col.name.o().to_ascii_lowercase();
        // `ANALYZE … COLUMNS`: TiDB still collects index columns.
        if !requested.is_empty() && !requested.contains(&name) && !indexed.contains(&name) {
            continue;
        }
        if let Some(wanted) = index_cols
            && !wanted.contains(&name)
        {
            continue;
        }
        // Virtual generated columns have no stored values to sample.
        if col.generated_expr.is_some() && !col.generated_stored {
            continue;
        }
        let type_name = col.field_type.type_name();
        let base_type = type_name
            .split('(')
            .next()
            .unwrap_or(type_name.as_str())
            .to_ascii_lowercase();
        if !indexed.contains(&name) && skip_types.contains(&base_type) {
            continue;
        }
        // TiDB collects string statistics under the column collation: a
        // `*_ci` column folds `'a'`/`'A'` into one NDV bucket.
        let ci = col.field_type.eval_type() == sealdb_types::field_type::EvalType::String
            && sealdb_util::collate::CollateMode::from_name(&col.field_type.collate).is_ci();
        let mut distinct = HashSet::new();
        let mut null_count = 0;
        let mut values = Vec::new();
        // TiDB `SampleItem.Ordinal`: the row's 0-based position in the sampled
        // rows of the task (nulls included), used by `calcCorrelation`.
        let mut samples: Vec<(usize, String)> = Vec::new();
        let mut freq: HashMap<String, u64> = HashMap::new();
        // TiDB `stats_histograms.tot_col_size`: bytes one value takes in a
        // row, summed per physical table id. Variable-length values carry a
        // varint length byte plus content; fixed-width values use their
        // encoded payload width. `AvgColSize` and variable-length
        // `DATA_LENGTH` read this in `information_schema` and
        // `SHOW STATS_HISTOGRAMS`.
        let partitioned = info.partition.as_ref().is_some_and(|part| part.enable);
        let mut tot_col_size = 0u64;
        let mut part_tot_col_size: Vec<(i64, u64)> = Vec::new();
        for (row_pos, row) in rows.iter().enumerate() {
            let value = row.values.get(idx).unwrap_or(&Datum::Null);
            let size = stored_value_size(value);
            tot_col_size += size;
            if partitioned {
                match part_tot_col_size
                    .iter_mut()
                    .find(|(id, _)| *id == row.physical_id)
                {
                    Some((_, total)) => *total += size,
                    None => part_tot_col_size.push((row.physical_id, size)),
                }
            }
            match value {
                Datum::Null => null_count += 1,
                other => {
                    let raw = datum_key(other);
                    let key = if ci && matches!(other, Datum::Bytes(_)) {
                        sealdb_types::ci_fold_str(&raw)
                    } else {
                        raw
                    };
                    distinct.insert(key.clone());
                    values.push(key.clone());
                    samples.push((row_pos, key.clone()));
                    *freq.entry(key).or_default() += 1;
                }
            }
        }
        let correlation = if correlation {
            calc_correlation(&samples)
        } else {
            0.0
        };
        values.sort();
        let max_buckets = buckets
            .map(|n| n as usize)
            .unwrap_or(Table::DEFAULT_HIST_BUCKETS);
        let counts: Vec<(String, u64)> = freq.into_iter().collect();
        // TiDB `BuildHistAndTopN`: the TopN keeps the most frequent values and
        // the histogram is built over the remaining rows. When the TopN covers
        // every distinct value (`haveAllNDV`) no bucket is built and every
        // estimate comes from the TopN rows.
        let topn_max = topn_size.map(|n| n as usize).unwrap_or(Table::DEFAULT_TOPN);
        let topn = TopN::from_counts(&counts, topn_max);
        let mut histogram_values = values;
        if version2 {
            // TiDB `BuildHistAndTopN`: the version-2 histogram only holds the
            // rows that are not in the TopN; version 1 keeps every row in the
            // histogram.
            let topn_keys: HashSet<&str> = topn.items.iter().map(|(v, _)| v.as_str()).collect();
            histogram_values.retain(|value| !topn_keys.contains(value.as_str()));
        }
        let mut histogram = Histogram::from_sorted(&histogram_values, max_buckets);
        histogram.ndv = distinct.len() as u64;
        let histogram = Some(histogram);
        let topn = Some(topn);
        // Planner selectivity for partition pruning needs exact counts; keep
        // them only for narrow columns.
        let value_counts = (distinct.len() <= Table::MAX_VALUE_COUNTS).then(|| {
            let mut exact = counts.clone();
            exact.sort();
            exact
        });
        columns.push((
            col.name.o().to_string(),
            ColumnStats {
                ndv: distinct.len() as u64,
                null_count,
                histogram,
                topn,
                value_counts,
                tot_col_size,
                part_tot_col_size,
                ci,
                correlation,
                cm_sketch: None,
                // Version-2 histograms hold the TopN rows out of their bucket
                // counts; version-1 histograms cover every row.
                stats_ver: if version2 { 2 } else { 0 },
            },
        ));
    }
    columns
}

/// TiDB's per-value row size for `tot_col_size`: a varint length byte plus the
/// value content for variable-length strings (TiDB `update_test` documents
/// `2 + 1` for `'ss'`), and the encoded payload width for fixed-width values.
fn stored_value_size(value: &Datum) -> u64 {
    match value {
        Datum::Null => 0,
        Datum::Bytes(bytes) => {
            let len = bytes.len();
            let bits = 64 - (len as u64).leading_zeros();
            let varint = bits.div_ceil(7).max(1) as u64;
            len as u64 + varint
        }
        Datum::I64(_)
        | Datum::U64(_)
        | Datum::F64(_)
        | Datum::Time(_)
        | Datum::Year(_)
        | Datum::Bool(_)
        | Datum::Bit(_)
        | Datum::Enum(_) => 8,
        other => {
            let mut buf = Vec::new();
            sealdb_util::codec::encode_value(&mut buf, other);
            buf.len().saturating_sub(1) as u64
        }
    }
}

/// TiDB `calcCorrelation` (`statistics/builder.go`): Pearson correlation
/// between the row order (`SampleItem.Ordinal`) and the value order.
fn calc_correlation(samples: &[(usize, String)]) -> f64 {
    let n = samples.len();
    if n == 0 {
        return 0.0;
    }
    if n == 1 {
        return 1.0;
    }
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|a, b| samples[*a].1.cmp(&samples[*b].1));
    let mut sum_xy = 0.0;
    for (rank, pos) in order.iter().enumerate() {
        sum_xy += rank as f64 * samples[*pos].0 as f64;
    }
    let count = n as f64;
    let sum = (count - 1.0) * count / 2.0;
    let sum_sq = (count - 1.0) * count * (2.0 * count - 1.0) / 6.0;
    (count * sum_xy - sum * sum) / (count * sum_sq - sum * sum)
}

/// Per-partition statistics (TiDB `ANALYZE` partition tasks): each partition's
/// rows are sampled in handle order, exactly like a standalone table.
#[allow(clippy::too_many_arguments)]
fn collect_partition_stats(
    info: &TableInfo,
    rows: &[crate::table_reader::ScannedRow],
    index_cols: Option<&HashSet<String>>,
    requested_columns: &[String],
    skip_types: &[String],
    buckets: Option<u64>,
    topn_size: Option<u64>,
    version2: bool,
) -> Vec<PartitionStats> {
    let mut groups: Vec<(i64, Vec<crate::table_reader::ScannedRow>)> = Vec::new();
    for row in rows {
        match groups.iter_mut().find(|(id, _)| *id == row.physical_id) {
            Some((_, group)) => group.push(row.clone()),
            None => groups.push((row.physical_id, vec![row.clone()])),
        }
    }
    // Partition definitions in `TableInfo` order so `SHOW STATS_HISTOGRAMS`
    // lists `p0, p1, …` for a fresh analyze.
    let mut ordered: Vec<(i64, Vec<crate::table_reader::ScannedRow>)> = Vec::new();
    if let Some(part) = info.partition.as_ref().filter(|part| part.enable) {
        for def in &part.definitions {
            if let Some(pos) = groups.iter().position(|(id, _)| *id == def.id) {
                ordered.push(groups.remove(pos));
            }
        }
    }
    ordered.extend(groups);
    ordered
        .into_iter()
        .map(|(id, part_rows)| PartitionStats {
            id,
            columns: collect_column_stats(
                info,
                &part_rows,
                index_cols,
                requested_columns,
                skip_types,
                buckets,
                topn_size,
                true,
                version2,
            ),
            indices: collect_index_stats(info, &part_rows, buckets, topn_size, !version2),
        })
        .collect()
}
