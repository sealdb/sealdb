// single-table UPDATE SET (ORDER BY / LIMIT) and two-table UPDATE JOIN.
// pessimistic UPDATE reads latest and takes exclusive locks.
// Completeness wave / not this feature: n-table UPDATE, UPDATE FROM, comma joins,
// RETURNING (not in TiDB v8.5.8 / MySQL 8.0), MySQL-protocol affected-row counts.
use crate::cte::{eval_named_cte, pre_evaluate_dml_predicate};
use crate::index::{delete_index_keys, write_index_keys};
use crate::internal::exec::Executor;
use crate::join::hash_join_v1::hash_join_pairs;
use crate::sortexec::sort::sort_rows_by;
use crate::table_reader::{ScannedRow, scan_table};
use sealdb_domain::Domain;
use sealdb_errno::{
    ERR_BAD_FIELD, ERR_BAD_NULL, ERR_CHECK_CONSTRAINT_VIOLATED, ERR_MULTI_UPDATE_KEY_CONFLICT,
    ERR_NO_DB, ERR_NO_PARTITION_FOR_GIVEN_VALUE, ERR_NO_REFERENCED_ROW_2, ERR_NO_SUCH_TABLE,
    ERR_NON_DEFAULT_VALUE_FOR_GENERATED_COLUMN, ERR_NON_UPDATABLE_TABLE,
    ERR_ROW_DOES_NOT_MATCH_GIVEN_PARTITION_SET, ERR_UNKNOWN_PARTITION, ERR_VIEW_CHECK_FAILED,
    Error, Result,
};
use sealdb_expression::{eval_expr_with_row, eval_filter, locate_partition_for_row, truthy};
use sealdb_kv::{LockWait, RowLock, Transaction, TxnHandle};
use sealdb_meta::{ColumnInfo, TableInfo};
use sealdb_parser::ast::ddl::TableName;
use sealdb_parser::ast::expressions::ValueExpr;
use sealdb_parser::ast::{Assignment, ExprNode, Join, JoinType, UpdateStmt, WithClause};
use sealdb_tablecodec::{
    encode_index_seek_prefix_collated, encode_row, encode_row_key_with_handle, next_prefix,
};
use sealdb_types::Datum;
use sealdb_util::chunk::Chunk;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// `UPDATE` executor: single-table path, or two-table JOIN via `hash_join_pairs`.
pub struct UpdateExec {
    domain: Arc<Domain>,
    stmt: UpdateStmt,
    current_db: String,
    txn: Arc<TxnHandle>,
    done: bool,
}

impl UpdateExec {
    pub fn new(
        domain: Arc<Domain>,
        stmt: UpdateStmt,
        current_db: impl Into<String>,
        txn: Arc<TxnHandle>,
    ) -> Self {
        Self {
            domain,
            stmt,
            current_db: current_db.into(),
            txn,
            done: false,
        }
    }
}

impl Executor for UpdateExec {
    fn open(&mut self) -> Result<()> {
        let prev = sealdb_expression::set_current_dml_table(Some(self.stmt.table.name.clone()));
        let prev_assign = crate::insert::set_update_assignment(true);
        let prev_ignore = crate::insert::set_ignore_mode(self.stmt.ignore);
        let out = self.open_stmt();
        crate::insert::set_ignore_mode(prev_ignore);
        crate::insert::set_update_assignment(prev_assign);
        sealdb_expression::set_current_dml_table(prev);
        out
    }

    fn next(&mut self) -> Result<Option<Chunk>> {
        if self.done {
            return Ok(None);
        }
        self.done = true;
        Ok(None)
    }

    fn close(&mut self) -> Result<()> {
        Ok(())
    }

    fn schema(&self) -> &[String] {
        &[]
    }
}

impl UpdateExec {
    /// `mysql.password_history` is a virtual table served from the privilege
    /// manager, so its `UPDATE` (used by password-policy tests to age rows)
    /// rewrites the manager's copy instead of table storage.
    fn is_password_history_update(&self) -> bool {
        let schema = self
            .stmt
            .table
            .schema
            .as_deref()
            .filter(|schema| !schema.is_empty())
            .unwrap_or(&self.current_db);
        schema.eq_ignore_ascii_case("mysql")
            && self
                .stmt
                .table
                .resolve_name()
                .eq_ignore_ascii_case("password_history")
    }

    fn update_password_history(&mut self, info: &TableInfo) -> Result<()> {
        use sealdb_types::{Time, TimeType};
        let col_names = col_names(info);
        let mut assignments = self.stmt.list.clone();
        for item in &mut assignments {
            if item
                .table
                .as_deref()
                .is_some_and(|table| table.eq_ignore_ascii_case(&self.stmt.table.name))
            {
                item.table = None;
            }
        }
        let mut matched: Vec<(Vec<Datum>, i64, i64)> = Vec::new();
        for row in self.domain.privilege().password_history_rows() {
            let mut ts = Time::from_unix_secs(
                row.timestamp_micros.div_euclid(1_000_000),
                TimeType::Timestamp,
            );
            ts.micro = row.timestamp_micros.rem_euclid(1_000_000) as u32;
            ts.fsp = 6;
            let values = vec![
                Datum::Bytes(row.host.clone().into_bytes()),
                Datum::Bytes(row.user.clone().into_bytes()),
                Datum::Time(ts),
                Datum::Bytes(row.password.clone().into_bytes()),
            ];
            if let Some(filter) = &self.stmt.selection
                && !eval_filter(filter, &col_names, &values)?
            {
                continue;
            }
            matched.push((values, row.timestamp_micros, 0));
        }
        sort_rows_by(&mut matched, &self.stmt.order_by, &col_names, |row| &row.0);
        if let Some(limit) = self.stmt.limit {
            matched.truncate(limit as usize);
        }
        let affected = matched.len() as u64;
        for (values, old_micros, _) in matched {
            let mut new_values = values.clone();
            apply_assignments(
                &assignments,
                &col_names,
                &values,
                col_names.len(),
                Some(&mut new_values),
                None,
            )?;
            cast_assigned_values(&assignments, info, &col_names, &mut new_values)?;
            let Datum::Time(new_ts) = &new_values[2] else {
                continue;
            };
            let new_micros = new_ts.to_unix_micros();
            if new_micros == old_micros {
                continue;
            }
            let host = String::from_utf8_lossy(&values[0].as_bytes()).into_owned();
            let user = String::from_utf8_lossy(&values[1].as_bytes()).into_owned();
            self.domain
                .privilege()
                .set_password_history_timestamp(&user, &host, old_micros, new_micros);
        }
        crate::internal::note_dml_affected(affected);
        crate::internal::set_dml_info(format!(
            "Rows matched: {affected}  Changed: {affected}  Warnings: {}",
            sealdb_expression::warnings_len()
        ));
        Ok(())
    }
    fn open_stmt(&mut self) -> Result<()> {
        if let Some(join) = self.stmt.join.clone() {
            if self.stmt.additional_joins.is_empty() {
                return self.update_join(&join);
            }
            return self.update_join_chain(&join);
        }
        if self
            .stmt
            .derived_tables
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&self.stmt.table.name))
        {
            return Err(Error::new(
                ERR_NON_UPDATABLE_TABLE,
                format!(
                    "The target table {} of the UPDATE is not updatable",
                    self.stmt.table.name
                ),
            ));
        }
        let info = load_table(&self.domain, &self.current_db, &self.stmt.table)?;
        if self.is_password_history_update() {
            return self.update_password_history(&info);
        }
        // `SET _tidb_rowid = …`: TiDB only accepts an explicit row handle on a
        // heap table with `tidb_opt_write_row_id`, otherwise 1105 (and a
        // single-integer PK table has no such column, 1054).
        if self
            .stmt
            .list
            .iter()
            .any(|assign| assign.column.eq_ignore_ascii_case("_tidb_rowid"))
        {
            crate::insert::check_write_row_id(&info)?;
            return Err(Error::new(
                sealdb_errno::ERR_UNKNOWN_ERROR,
                "insert, update and replace statements for _tidb_rowid are not supported",
            ));
        }
        let col_names = col_names(&info);
        // `UPDATE t t1 SET t1.c = …`: the single-table path labels its columns
        // without a qualifier, so an assignment targeting the statement's alias
        // (or the physical name behind it) is unqualified here.
        let mut list = self.stmt.list.clone();
        for item in &mut list {
            if let Some(table) = item.table.as_deref()
                && (table.eq_ignore_ascii_case(&self.stmt.table.name)
                    || self
                        .stmt
                        .table
                        .physical
                        .as_deref()
                        .is_some_and(|p| table.eq_ignore_ascii_case(p)))
            {
                item.table = None;
            }
        }
        let assignments =
            resolve_default_assignments(&list, &[(info.name.o(), &info, 0)], &col_names)?;
        // A heap / common-handle table exposes `_tidb_rowid` to predicates; the
        // execute-time filter sees the scanned row's handle as that column.
        let rowid_eval = !info.pk_is_handle;
        let mut eval_names = col_names.clone();
        if rowid_eval {
            eval_names.push("_tidb_rowid".to_string());
        }
        let eval_row = |scanned: &crate::table_reader::ScannedRow| {
            let mut values = scanned.values.clone();
            if rowid_eval {
                values.push(Datum::I64(scanned.handle));
            }
            values
        };
        let lock = dml_row_lock(&self.txn)?;
        let cte_runner = crate::builder::cte_runner();
        // A correlated `WHERE` subquery (`(SELECT count(*) … WHERE inner.a <= t.a)`)
        // has to be bound to each scanned row and run there; the uncorrelated
        // form is pre-evaluated once. Same split as `DeleteExec`.
        let correlated = self
            .stmt
            .selection
            .as_ref()
            .is_some_and(ExprNode::has_subquery);
        let filter = match &self.stmt.selection {
            Some(expr) if !correlated => Some(pre_evaluate_dml_predicate(
                expr,
                &self.domain,
                &self.current_db,
                &self.txn,
                &cte_runner,
            )?),
            _ => None,
        };
        // Prune on the pre-evaluated predicate: a raw scalar subquery cannot be
        // reasoned about and would prune every partition away.
        let mut physical = sealdb_planner::core::prune_partitions(&info, filter.as_ref());
        let targets = resolve_partition_ids(&info, &self.stmt.table.partition_names)?;
        if !targets.is_empty() {
            physical.retain(|id| targets.contains(id));
        }
        let snapshot = scan_table(&self.txn, &info, lock, LockWait::Block, &physical)?;
        enforce_truncating_comparisons(&info, filter.as_ref(), self.stmt.ignore)?;
        let outer_tables = [
            self.stmt.table.name.clone(),
            self.stmt.table.resolve_name().to_string(),
        ];
        let mut matched = Vec::new();
        for scanned in &snapshot {
            let row_filter = if correlated {
                let values = eval_row(scanned);
                self.stmt.selection.as_ref().map(|expr| {
                    crate::delete::substitute_outer_columns(
                        expr,
                        &outer_tables,
                        &eval_names,
                        &values,
                    )
                })
            } else {
                filter.clone()
            };
            let row_filter = match row_filter {
                Some(expr) => Some(pre_evaluate_dml_predicate(
                    &expr,
                    &self.domain,
                    &self.current_db,
                    &self.txn,
                    &cte_runner,
                )?),
                None => None,
            };
            if let Some(filter) = &row_filter {
                if correlated {
                    enforce_truncating_comparisons(&info, Some(filter), self.stmt.ignore)?;
                }
                if !eval_filter(filter, &eval_names, &eval_row(scanned))? {
                    continue;
                }
            }
            matched.push(scanned.clone());
        }
        sort_rows_by(&mut matched, &self.stmt.order_by, &col_names, |row| {
            &row.values
        });
        if let Some(limit) = self.stmt.limit {
            matched.truncate(limit as usize);
        }
        let matched_count = matched.len() as u64;
        let update_mem: u64 = matched
            .iter()
            .map(|row| sealdb_expression::row_mem_size(&row.values) + 64)
            .sum();
        sealdb_expression::consume_query_mem(update_mem)?;
        // Compute every row's new values first, so uniqueness / partition
        // errors abort the statement before any write (TiDB statement atomicity).
        let mut plans: Vec<(crate::table_reader::ScannedRow, Vec<Datum>)> =
            Vec::with_capacity(matched.len());
        for scanned in matched {
            let mut new_values = scanned.values.clone();
            // `SET c = (SELECT … WHERE inner.k = outer.k)`: bind the outer
            // row's columns so the subquery becomes uncorrelated and can run.
            let list = bind_outer_assignments(
                &assignments,
                &info,
                self.stmt.table.name.as_str(),
                &col_names,
                &scanned.values,
                &self.domain,
                &self.current_db,
                &self.txn,
                &cte_runner,
            )?;
            apply_assignments(
                &list,
                &col_names,
                &scanned.values,
                col_names.len(),
                Some(&mut new_values),
                None,
            )?;
            cast_assigned_values(&assignments, &info, &col_names, &mut new_values)?;
            crate::insert::fill_generated_columns(&info, &mut new_values)?;
            reject_null_not_null(&info, &mut new_values, self.stmt.ignore)?;
            if enforce_check_constraints(&info, &new_values, self.stmt.ignore)? {
                continue;
            }
            crate::insert::bump_auto_increment(&self.domain, &info, &new_values)?;
            let child = fk_child_violation(
                &self.domain,
                &self.txn,
                &self.current_db,
                &info,
                &scanned.values,
                &new_values,
            )?;
            if apply_fk_outcome(child, self.stmt.ignore)? {
                continue;
            }
            let parent = fk_parent_violation(
                &self.domain,
                &self.txn,
                &self.current_db,
                &info,
                &scanned.values,
                &new_values,
            )?;
            if apply_fk_outcome(parent, self.stmt.ignore)? {
                continue;
            }
            if let Some(check) = &self.stmt.check_option_where
                && !eval_filter(check, &col_names, &new_values)?
            {
                let view = self
                    .stmt
                    .check_option_view
                    .clone()
                    .unwrap_or_else(|| self.stmt.table.name.clone());
                return Err(Error::new(
                    ERR_VIEW_CHECK_FAILED,
                    format!("CHECK OPTION failed '{view}'"),
                ));
            }
            // An explicit `PARTITION (p…)` clause rejects a row that lands
            // elsewhere before uniqueness conflicts are considered.
            if !targets.is_empty()
                && !check_partition_target(&info, &new_values, &targets, self.stmt.ignore)?
            {
                continue;
            }
            plans.push((scanned, new_values));
        }
        // Duplicate keys surface before "no partition for value" just as TiDB's
        // row-by-row apply does for the rows it has already written.
        let validation_snapshot = if info.indices.iter().any(|idx| idx.unique)
            && physical.len() < info.physical_ids().len()
        {
            scan_table(
                &self.txn,
                &info,
                lock,
                LockWait::Block,
                &info.physical_ids(),
            )?
        } else {
            snapshot.clone()
        };
        let mut keep =
            validate_update_uniqueness(&info, &validation_snapshot, &plans, self.stmt.ignore)?;
        for (i, (_, new_values)) in plans.iter().enumerate() {
            if keep[i] {
                keep[i] = check_partition_target(&info, new_values, &targets, self.stmt.ignore)?;
            }
        }
        let writes: Vec<(ScannedRow, Vec<Datum>)> = plans
            .into_iter()
            .zip(keep)
            .filter(|((scanned, new_values), keep)| *keep && *new_values != scanned.values)
            .map(|((scanned, new_values), _)| (scanned, new_values))
            .collect();
        let changed = writes.len() as u64;
        self.txn.with_txn(|txn| {
            apply_row_updates(txn, &info, &writes)?;
            let updates: Vec<(&[Datum], &[Datum])> = writes
                .iter()
                .map(|(scanned, new_values)| (scanned.values.as_slice(), new_values.as_slice()))
                .collect();
            apply_update_cascades_batch(txn, &self.domain, &self.current_db, &info, &updates)?;
            Ok(())
        })?;
        crate::internal::note_dml_affected(changed);
        crate::internal::set_dml_info(format!(
            "Rows matched: {matched_count}  Changed: {changed}  Warnings: {}",
            sealdb_expression::warnings_len()
        ));
        Ok(())
    }
}

/// Merge one alias's rewritten row into the per-handle accumulator; overrides
/// are the columns this alias changed versus the scanned base row.
#[allow(clippy::type_complexity)]
fn record_join_row(
    merged: &mut HashMap<(i64, i64, i64), (ScannedRow, Vec<Datum>, Vec<(usize, Datum)>)>,
    info: &TableInfo,
    scanned: &ScannedRow,
    values: &[Datum],
) {
    let key = (info.id, scanned.physical_id, scanned.handle);
    let overrides: Vec<(usize, Datum)> = values
        .iter()
        .enumerate()
        .filter(|(i, v)| scanned.values.get(*i) != Some(*v))
        .map(|(i, v)| (i, v.clone()))
        .collect();
    let entry = merged
        .entry(key)
        .or_insert_with(|| (scanned.clone(), scanned.values.clone(), Vec::new()));
    entry.2.extend(overrides);
}

impl UpdateExec {
    /// `UPDATE t1 JOIN t2 ON ... SET ...`: join, assign, coalesce by handle, write.
    fn update_join(&mut self, join: &Join) -> Result<()> {
        let lock = dml_row_lock(&self.txn)?;
        let (left_names, left_rows, left_info) = scan_dml_side(
            &self.domain,
            &self.current_db,
            &self.txn,
            self.stmt.with.as_ref(),
            &join.left,
            lock,
        )?;
        let (right_names, right_rows, right_info) = scan_dml_side(
            &self.domain,
            &self.current_db,
            &self.txn,
            self.stmt.with.as_ref(),
            &join.right,
            lock,
        )?;
        let left_rowid = dml_side_rowid(left_info.as_ref());
        let right_rowid = dml_side_rowid(right_info.as_ref());
        let schema = joined_schema_with_rowid(
            &join.left,
            &left_names,
            left_rowid,
            &join.right,
            &right_names,
            right_rowid,
            &self.current_db,
        );
        let mut tables: Vec<(&str, &TableInfo, usize)> = Vec::new();
        if let Some(info) = left_info.as_ref() {
            tables.push((join.left.name.as_str(), info, 0));
        }
        if let Some(info) = right_info.as_ref() {
            tables.push((
                join.right.name.as_str(),
                info,
                left_names.len() + usize::from(left_rowid),
            ));
        }
        let assignments = resolve_default_assignments(&self.stmt.list, &tables, &schema)?;
        reject_derived_assignments(&assignments, &tables, &schema, &self.stmt.derived_tables)?;
        check_multi_update_key(&tables, &assignments, &schema)?;
        let left_values: Vec<Vec<Datum>> = left_rows.iter().map(|r| r.values.clone()).collect();
        let right_values: Vec<Vec<Datum>> = right_rows.iter().map(|r| r.values.clone()).collect();
        let pairs = hash_join_pairs(join, &left_names, &right_names, &left_values, &right_values)?;
        let left_width = left_names.len();
        // Schema slot where the right side starts (past the left rowid label).
        let right_start = left_width + usize::from(left_rowid);
        // A self-join addresses one physical row through both aliases: their
        // assignments merge (base values plus per-alias column overrides).
        type JoinRow = (ScannedRow, Vec<Datum>, Vec<(usize, Datum)>);
        let mut merged: HashMap<(i64, i64, i64), JoinRow> = HashMap::new();
        let ignore = self.stmt.ignore;
        for (left_i, right_i) in pairs {
            let left_row = left_i.map(|i| &left_rows[i]);
            let right_row = right_i.map(|i| &right_rows[i]);
            let joined = joined_values_with_rowid(
                left_row,
                right_row,
                left_width,
                right_names.len(),
                left_rowid,
                right_rowid,
            );
            // A join `ON` without a hash key (the flattened derived-table arm's
            // predicate) is evaluated here; the hash pairing above already
            // enforced the equality key.
            if matches!(join.tp, JoinType::Inner | JoinType::Cross)
                && !eval_filter(&join.on, &schema, &joined)?
            {
                continue;
            }
            if let Some(filter) = &self.stmt.selection
                && !eval_filter(filter, &schema, &joined)?
            {
                continue;
            }
            let mut left_new = left_row.map(|r| r.values.clone());
            let mut right_new = right_row.map(|r| r.values.clone());
            apply_assignments(
                &assignments,
                &schema,
                &joined,
                right_start,
                left_new.as_deref_mut(),
                right_new.as_deref_mut(),
            )?;
            cast_joined_assigned_values(
                &assignments,
                &schema,
                right_start,
                left_info.as_ref(),
                right_info.as_ref(),
                &mut left_new,
                &mut right_new,
            )?;
            if let (Some(info), Some(scanned), Some(values)) = (&left_info, left_row, left_new) {
                record_join_row(&mut merged, info, scanned, &values);
            }
            if let (Some(info), Some(scanned), Some(values)) = (&right_info, right_row, right_new) {
                record_join_row(&mut merged, info, scanned, &values);
            }
        }
        let update_mem: u64 = merged
            .values()
            .map(|(_, base, _)| sealdb_expression::row_mem_size(base) + 64)
            .sum();
        sealdb_expression::consume_query_mem(update_mem)?;
        let mut matched = 0u64;
        let mut changed = 0u64;
        self.txn.with_txn(|txn| {
            for ((table_id, _, _), (scanned, base, overrides)) in merged {
                let Some(info) = left_info
                    .as_ref()
                    .filter(|info| info.id == table_id)
                    .or_else(|| right_info.as_ref().filter(|info| info.id == table_id))
                else {
                    continue;
                };
                // A table that the SET list does not address contributes join
                // rows but is neither matched nor changed (TiDB counts the
                // target rows of the updated tables only).
                if overrides.is_empty() {
                    continue;
                }
                matched += 1;
                let mut values = base;
                for (slot, value) in overrides {
                    values[slot] = value;
                }
                if values == scanned.values {
                    continue;
                }
                crate::insert::fill_generated_columns(info, &mut values)?;
                reject_null_not_null(info, &mut values, ignore)?;
                if enforce_check_constraints(info, &values, ignore)? {
                    continue;
                }
                let targets = if left_info.as_ref().is_some_and(|i| i.id == table_id) {
                    resolve_partition_ids(info, &join.left.partition_names)?
                } else {
                    resolve_partition_ids(info, &join.right.partition_names)?
                };
                if !targets.is_empty() && !check_partition_target(info, &values, &targets, ignore)?
                {
                    continue;
                }
                if values != scanned.values {
                    changed += 1;
                    apply_row_update(txn, info, &scanned, values)?;
                }
            }
            Ok(())
        })?;
        crate::internal::note_dml_affected(changed);
        crate::internal::set_dml_info(format!(
            "Rows matched: {matched}  Changed: {changed}  Warnings: {}",
            sealdb_expression::warnings_len()
        ));
        Ok(())
    }
}

impl UpdateExec {
    /// `UPDATE t1, t2, t3 SET …` / three-table JOIN: same row-by-row apply as
    /// the two-table path, but over a flat join chain (comma lists become
    /// `JOIN … ON TRUE`, so the product is filtered by `ON` / `WHERE`).
    fn update_join_chain(&mut self, join: &Join) -> Result<()> {
        let lock = dml_row_lock(&self.txn)?;
        let mut factors: Vec<Join> = vec![join.clone()];
        factors.extend(self.stmt.additional_joins.iter().cloned());
        let mut chain_tables = vec![join.left.clone()];
        chain_tables.extend(factors.iter().map(|factor| factor.right.clone()));
        let sides = chain_tables.len();
        let mut names = Vec::with_capacity(sides);
        let mut rows = Vec::with_capacity(sides);
        let mut infos: Vec<Option<TableInfo>> = Vec::with_capacity(sides);
        for table in &chain_tables {
            let (side_names, side_rows, side_info) = scan_dml_side(
                &self.domain,
                &self.current_db,
                &self.txn,
                self.stmt.with.as_ref(),
                table,
                lock,
            )?;
            names.push(side_names);
            rows.push(side_rows);
            infos.push(side_info);
        }
        let rowid_sides: Vec<bool> = infos
            .iter()
            .map(|info| dml_side_rowid(info.as_ref()))
            .collect();
        let mut offsets = Vec::with_capacity(sides);
        let mut width = 0usize;
        for (side, side_names) in names.iter().enumerate() {
            offsets.push(width);
            width += side_names.len() + usize::from(rowid_sides[side]);
        }
        let schema: Vec<String> =
            chain_tables
                .iter()
                .zip(&names)
                .zip(&rowid_sides)
                .flat_map(|((table, cols), rowid)| {
                    cols.iter()
                        .map(|c| qualified_column_label(table, c, &self.current_db))
                        .chain(rowid.then(|| {
                            qualified_column_label(table, "_tidb_rowid", &self.current_db)
                        }))
                        .collect::<Vec<_>>()
                })
                .collect();
        let tables: Vec<(&str, &TableInfo, usize)> = chain_tables
            .iter()
            .zip(infos.iter())
            .zip(offsets.iter())
            .filter_map(|((table, info), offset)| {
                info.as_ref()
                    .map(|info| (table.name.as_str(), info, *offset))
            })
            .collect();
        let assignments = resolve_default_assignments(&self.stmt.list, &tables, &schema)?;
        reject_derived_assignments(&assignments, &tables, &schema, &self.stmt.derived_tables)?;
        check_multi_update_key(&tables, &assignments, &schema)?;
        // Aliases of one physical table may target the same row; assignments
        // from every alias merge onto that row (first base values, then each
        // alias's overrides in SET order).
        type ChainRow = (ScannedRow, Vec<Datum>, Vec<(usize, Datum)>);
        let mut merged: HashMap<(i64, i64, i64), ChainRow> = HashMap::new();
        let ignore = self.stmt.ignore;
        // Incrementally build left-deep join combinations, preserving unmatched
        // rows for outer joins (NULL-padded on the missing side) and tracking
        // which base rows actually contributed.
        type Combo = (Vec<Option<usize>>, Vec<Datum>);
        let mut combos: Vec<Combo> = rows[0]
            .iter()
            .enumerate()
            .map(|(i, row)| {
                let mut values = row.values.clone();
                if rowid_sides[0] {
                    values.push(Datum::I64(row.handle));
                }
                values.resize(width, Datum::Null);
                (vec![Some(i)], values)
            })
            .collect();
        for side in 1..sides {
            let factor = &factors[side - 1];
            let start = offsets[side];
            let rowid_offset = start + names[side].len();
            let end = rowid_offset + usize::from(rowid_sides[side]);
            let mut next: Vec<Combo> = Vec::new();
            let mut matched_right = vec![false; rows[side].len()];
            for (indices, base_row) in &combos {
                let mut any_match = false;
                for (right_i, row) in rows[side].iter().enumerate() {
                    let mut candidate = base_row.clone();
                    for (k, value) in row.values.iter().enumerate() {
                        candidate[start + k] = value.clone();
                    }
                    if rowid_sides[side] {
                        candidate[rowid_offset] = Datum::I64(row.handle);
                    }
                    let on_true =
                        matches!(&factor.on, ExprNode::Value(v) if v.datum == Datum::I64(1));
                    if !on_true && !eval_filter(&factor.on, &schema, &candidate)? {
                        continue;
                    }
                    let mut new_indices = indices.clone();
                    new_indices.push(Some(right_i));
                    next.push((new_indices, candidate));
                    matched_right[right_i] = true;
                    any_match = true;
                }
                if factor.tp == JoinType::LeftOuter && !any_match {
                    let mut candidate = base_row.clone();
                    for slot in &mut candidate[start..end] {
                        *slot = Datum::Null;
                    }
                    let mut new_indices = indices.clone();
                    new_indices.push(None);
                    next.push((new_indices, candidate));
                }
            }
            if factor.tp == JoinType::RightOuter {
                for (right_i, row) in rows[side].iter().enumerate() {
                    if matched_right[right_i] {
                        continue;
                    }
                    let mut candidate = vec![Datum::Null; width];
                    for (k, value) in row.values.iter().enumerate() {
                        candidate[start + k] = value.clone();
                    }
                    if rowid_sides[side] {
                        candidate[rowid_offset] = Datum::I64(row.handle);
                    }
                    let mut new_indices = vec![None; side];
                    new_indices.push(Some(right_i));
                    next.push((new_indices, candidate));
                }
            }
            combos = next;
        }
        for (indices, joined) in combos {
            if let Some(selection) = &self.stmt.selection
                && !eval_filter(selection, &schema, &joined)?
            {
                continue;
            }
            // Overrides are grouped per alias: TiDB applies each alias's
            // rewritten row in join order, so a later alias wins when two
            // aliases assign the same column.
            let mut per_side: Vec<Vec<(usize, Datum)>> = vec![Vec::new(); sides];
            for item in &assignments {
                let idx = find_schema_index(&schema, item.table.as_deref(), &item.column)?;
                let Some((side, slot)) = offsets
                    .iter()
                    .enumerate()
                    .find(|(i, start)| {
                        idx >= **start
                            && idx < **start + names[*i].len() + usize::from(rowid_sides[*i])
                    })
                    .map(|(i, start)| (i, idx - start))
                else {
                    continue;
                };
                let Some(info) = infos[side].as_ref() else {
                    continue;
                };
                let Some(col) = info.columns.get(slot) else {
                    continue;
                };
                let value = eval_expr_with_row(&item.expr, &schema, &joined)?;
                let value = crate::insert::cast_for_column(&value, col)?;
                per_side[side].push((slot, value));
            }
            for (side, overrides) in per_side.into_iter().enumerate() {
                if overrides.is_empty() {
                    continue;
                }
                let Some(info) = infos[side].as_ref() else {
                    continue;
                };
                let Some(Some(row_i)) = indices.get(side).copied() else {
                    continue;
                };
                let scanned = &rows[side][row_i];
                let key = (info.id, scanned.physical_id, scanned.handle);
                let entry = merged
                    .entry(key)
                    .or_insert_with(|| (scanned.clone(), scanned.values.clone(), Vec::new()));
                entry.2.extend(overrides);
            }
        }
        let update_mem: u64 = merged
            .values()
            .map(|(_, base, _)| sealdb_expression::row_mem_size(base) + 64)
            .sum();
        sealdb_expression::consume_query_mem(update_mem)?;
        let mut matched = 0u64;
        let mut changed = 0u64;
        self.txn.with_txn(|txn| {
            for ((table_id, _, _), (scanned, base, overrides)) in merged {
                let Some(info) = infos
                    .iter()
                    .flatten()
                    .find(|info| info.id == table_id)
                    .cloned()
                else {
                    continue;
                };
                let mut values = base;
                for (slot, value) in overrides {
                    values[slot] = value;
                }
                matched += 1;
                if values == scanned.values {
                    continue;
                }
                crate::insert::fill_generated_columns(&info, &mut values)?;
                reject_null_not_null(&info, &mut values, ignore)?;
                if enforce_check_constraints(&info, &values, ignore)? {
                    continue;
                }
                let partition_names = chain_tables
                    .iter()
                    .zip(infos.iter())
                    .find_map(|(table, side_info)| {
                        side_info
                            .as_ref()
                            .is_some_and(|side_info| side_info.id == table_id)
                            .then_some(table.partition_names.as_slice())
                    })
                    .unwrap_or(&[]);
                let targets = resolve_partition_ids(&info, partition_names)?;
                if !targets.is_empty() && !check_partition_target(&info, &values, &targets, ignore)?
                {
                    continue;
                }
                if values != scanned.values {
                    changed += 1;
                    apply_row_update(txn, &info, &scanned, values)?;
                }
            }
            Ok(())
        })?;
        crate::internal::note_dml_affected(changed);
        crate::internal::set_dml_info(format!(
            "Rows matched: {matched}  Changed: {changed}  Warnings: {}",
            sealdb_expression::warnings_len()
        ));
        Ok(())
    }
}

/// Scan a base table or materialize a CTE for UPDATE/DELETE JOIN.
pub(crate) fn scan_dml_side(
    domain: &Arc<Domain>,
    current_db: &str,
    txn: &Arc<TxnHandle>,
    with: Option<&WithClause>,
    table: &TableName,
    lock: RowLock,
) -> Result<(Vec<String>, Vec<ScannedRow>, Option<TableInfo>)> {
    if let Some(with) = with
        && table.schema.as_deref().is_none_or(str::is_empty)
        && with.find(&table.name).is_some()
    {
        let cte_runner = crate::builder::cte_runner();
        let out = eval_named_cte(&table.name, with, domain, current_db, txn, &cte_runner)?;
        let rows = out
            .rows
            .into_iter()
            .enumerate()
            .map(|(i, values)| ScannedRow {
                handle: i as i64,
                physical_id: 0,
                values,
            })
            .collect();
        return Ok((out.columns, rows, None));
    }
    let info = load_table(domain, current_db, table)?;
    let names = col_names(&info);
    let targets = resolve_partition_ids(&info, &table.partition_names)?;
    let mut physical = sealdb_planner::core::prune_partitions(&info, None);
    if !targets.is_empty() {
        physical.retain(|id| targets.contains(id));
    }
    let rows = scan_table(txn, &info, lock, LockWait::Block, &physical)?;
    Ok((names, rows, Some(info)))
}

/// Resolve `schema.table` against the session infoschema.
pub(crate) fn load_table(domain: &Domain, current_db: &str, name: &TableName) -> Result<TableInfo> {
    let (schema, table) = name.qualified(current_db);
    if schema.is_empty() {
        return Err(Error::new(ERR_NO_DB, "No database selected"));
    }
    domain
        .infoschema()
        .table_by_name(&schema, &table)
        .cloned()
        .ok_or_else(|| {
            Error::new(
                ERR_NO_SUCH_TABLE,
                format!("Table '{schema}.{table}' doesn't exist"),
            )
        })
}

/// Unqualified column names in table order (join schema is qualified separately).
pub(crate) fn col_names(info: &TableInfo) -> Vec<String> {
    info.columns
        .iter()
        .map(|c| c.name.o().to_string())
        .collect()
}

pub(crate) fn dml_row_lock(txn: &TxnHandle) -> Result<RowLock> {
    Ok(if txn.with_txn(|txn| Ok(txn.is_pessimistic()))? {
        RowLock::Exclusive
    } else {
        RowLock::None
    })
}

/// Case-insensitive schema+name equality after applying `current_db`.
/// Match a multi-table DELETE target list entry against a FROM/JOIN factor.
/// An aliased factor is only addressable by its alias (`DELETE t1 FROM t1 AS a`
/// is an unknown table in TiDB).
pub(crate) fn table_matches(target: &TableName, source: &TableName, current_db: &str) -> bool {
    // An aliased table factor is addressable in a multi-table DELETE only by
    // its alias, and the alias cannot be schema-qualified.
    if source.physical.is_some() {
        return target.schema.as_deref().is_none_or(str::is_empty)
            && target.name.eq_ignore_ascii_case(&source.name);
    }
    let (target_schema, target_name) = target.qualified(current_db);
    let source_schema = source
        .schema
        .as_deref()
        .filter(|schema| !schema.is_empty())
        .unwrap_or(current_db);
    source_schema.eq_ignore_ascii_case(&target_schema)
        && source.name.eq_ignore_ascii_case(&target_name)
}

/// Concatenate `t.col` names so join filters and SET exprs can resolve both sides.
/// A schema-qualified table keeps its database in the label (`db.t.col`), so a
/// join across two databases can tell same-named tables apart.
pub(crate) fn qualified_column_label(
    table: &sealdb_parser::ast::TableName,
    column: &str,
    current_db: &str,
) -> String {
    match table.schema.as_deref().filter(|schema| !schema.is_empty()) {
        Some(schema) => format!("{schema}.{}.{column}", table.name),
        // An unaliased table in the current database is addressable by its
        // schema-qualified name (`db.t.col`) in UPDATE/DELETE assignments even
        // though the factor itself did not spell the schema.
        None if table.physical.is_none() && !current_db.is_empty() => {
            format!("{current_db}.{}.{column}", table.name)
        }
        None => format!("{}.{column}", table.name),
    }
}

pub(crate) fn joined_schema(
    left_table: &sealdb_parser::ast::TableName,
    left_names: &[String],
    right_table: &sealdb_parser::ast::TableName,
    right_names: &[String],
    current_db: &str,
) -> Vec<String> {
    left_names
        .iter()
        .map(|c| qualified_column_label(left_table, c, current_db))
        .chain(
            right_names
                .iter()
                .map(|c| qualified_column_label(right_table, c, current_db)),
        )
        .collect()
}

/// A heap table in a DML join exposes its handle as `_tidb_rowid` to the join
/// filter (non-transactional DML can name it as the shard column).
pub(crate) fn dml_side_rowid(info: Option<&TableInfo>) -> bool {
    info.is_some_and(|info| !info.pk_is_handle && !info.common_handle)
}

/// `joined_schema` plus the hidden `_tidb_rowid` label of each heap side.
pub(crate) fn joined_schema_with_rowid(
    left_table: &sealdb_parser::ast::TableName,
    left_names: &[String],
    left_rowid: bool,
    right_table: &sealdb_parser::ast::TableName,
    right_names: &[String],
    right_rowid: bool,
    current_db: &str,
) -> Vec<String> {
    let mut out = joined_schema(left_table, left_names, right_table, right_names, current_db);
    if left_rowid {
        out.insert(left_names.len(), format!("{}._tidb_rowid", left_table.name));
    }
    if right_rowid {
        out.push(format!("{}._tidb_rowid", right_table.name));
    }
    out
}

/// `concat_optional` plus each heap side's hidden `_tidb_rowid` value.
pub(crate) fn joined_values_with_rowid(
    left_row: Option<&ScannedRow>,
    right_row: Option<&ScannedRow>,
    left_width: usize,
    right_width: usize,
    left_rowid: bool,
    right_rowid: bool,
) -> Vec<Datum> {
    let mut out = concat_optional(left_row, right_row, left_width, right_width);
    if left_rowid {
        let value = left_row.map_or(Datum::Null, |row| Datum::I64(row.handle));
        out.insert(left_width, value);
    }
    if right_rowid {
        out.push(right_row.map_or(Datum::Null, |row| Datum::I64(row.handle)));
    }
    out
}

/// Concatenate optional join sides; unmatched outer rows are padded with NULL.
fn concat_optional(
    left: Option<&ScannedRow>,
    right: Option<&ScannedRow>,
    left_width: usize,
    right_width: usize,
) -> Vec<Datum> {
    let mut row = match left {
        Some(scanned) => scanned.values.clone(),
        None => vec![Datum::Null; left_width],
    };
    match right {
        Some(scanned) => row.extend_from_slice(&scanned.values),
        None => row.extend(std::iter::repeat_n(Datum::Null, right_width)),
    }
    row
}

/// Evaluate SET exprs against the original joined row, then write into left/right copies.
pub(crate) fn apply_assignments(
    list: &[Assignment],
    schema: &[String],
    original: &[Datum],
    left_width: usize,
    mut left_values: Option<&mut [Datum]>,
    mut right_values: Option<&mut [Datum]>,
) -> Result<()> {
    for item in list {
        let idx = find_schema_index(schema, item.table.as_deref(), &item.column)?;
        let value = eval_expr_with_row(&item.expr, schema, original)?;
        if idx < left_width {
            if let Some(left) = left_values.as_mut()
                && let Some(slot) = left.get_mut(idx)
            {
                *slot = value;
            }
        } else if let Some(right) = right_values.as_mut()
            && let Some(slot) = right.get_mut(idx - left_width)
        {
            *slot = value;
        }
    }
    Ok(())
}

/// `(db, child table, fk, referenced table)` that blocks this UPDATE.
type FkViolation = (i32, String);

/// Body TiDB renders for both 1451 and 1452 (`… constaint fails (...)`),
/// including the `ON DELETE` / `ON UPDATE` actions `FKInfo.String` appends.
pub(crate) fn fk_failure_body(
    db: &str,
    child: &TableInfo,
    fk: &sealdb_meta::ForeignKeyInfo,
    parent: &str,
) -> String {
    let columns = fk.cols.join("`, `");
    let refs = if fk.ref_cols.is_empty() {
        "id".to_string()
    } else {
        fk.ref_cols.join("`, `")
    };
    let mut actions = String::new();
    if fk.on_delete_cascade {
        actions.push_str(" ON DELETE CASCADE");
    } else if fk.on_delete_set_null {
        actions.push_str(" ON DELETE SET NULL");
    }
    if fk.on_update_cascade {
        actions.push_str(" ON UPDATE CASCADE");
    } else if fk.on_update_set_null {
        actions.push_str(" ON UPDATE SET NULL");
    }
    format!(
        "(`{db}`.`{}`, CONSTRAINT `{}` FOREIGN KEY (`{columns}`) REFERENCES `{parent}` (`{refs}`){actions})",
        child.name.o(),
        fk.name
    )
}

/// Child-side FK check for one post-update row (`1452`): every non-NULL FK
/// value must match a row in the referenced table.
pub(crate) fn fk_child_violation(
    domain: &Domain,
    txn: &Arc<TxnHandle>,
    db: &str,
    info: &TableInfo,
    old_values: &[Datum],
    values: &[Datum],
) -> Result<Option<FkViolation>> {
    if !sealdb_planner::core::foreign_key_checks() {
        return Ok(None);
    }
    let names = col_names(info);
    for fk in &info.foreign_keys {
        if fk.invalid {
            continue;
        }
        let Some(local): Option<Vec<usize>> = fk
            .cols
            .iter()
            .map(|c| names.iter().position(|n| n.eq_ignore_ascii_case(c)))
            .collect()
        else {
            continue;
        };
        let key_values: Vec<Datum> = local.iter().map(|&i| values[i].clone()).collect();
        let old_key: Vec<Datum> = local.iter().map(|&i| old_values[i].clone()).collect();
        if key_values.iter().any(Datum::is_null) || key_values == old_key {
            continue;
        }
        let parent_schema = fk.ref_schema.as_deref().unwrap_or(db);
        let Some(parent) = domain
            .infoschema()
            .table_by_name(parent_schema, &fk.ref_table)
            .cloned()
        else {
            continue;
        };
        let parent_names = col_names(&parent);
        let ref_cols: Vec<String> = if fk.ref_cols.is_empty() {
            parent
                .indices
                .iter()
                .find(|idx| idx.primary)
                .map(|idx| idx.columns.iter().map(|c| c.name.o().to_string()).collect())
                .unwrap_or_default()
        } else {
            fk.ref_cols.clone()
        };
        let Some(ref_idx): Option<Vec<usize>> = ref_cols
            .iter()
            .map(|c| parent_names.iter().position(|n| n.eq_ignore_ascii_case(c)))
            .collect()
        else {
            continue;
        };
        let physical = sealdb_planner::core::prune_partitions(&parent, None);
        let parent_rows = scan_table(txn, &parent, RowLock::None, LockWait::Block, &physical)?;
        let exists = parent_rows.iter().any(|row| {
            ref_idx.iter().zip(&key_values).all(|(&i, value)| {
                !row.values[i].is_null()
                    && (row.values[i] == *value
                        || sealdb_expression::datum_sql_eq(&row.values[i], value).unwrap_or(false))
            })
        });
        if !exists {
            return Ok(Some((
                ERR_NO_REFERENCED_ROW_2,
                format!(
                    "Cannot add or update a child row: a foreign key constraint fails {}",
                    fk_failure_body(db, info, fk, parent.name.o())
                ),
            )));
        }
    }
    Ok(None)
}

/// Child-side FK check for a freshly inserted row (`1452`): every local
/// foreign key whose values are all non-NULL must find a parent row. Unlike
/// an UPDATE, the cascading action does not matter here.
pub(crate) fn fk_insert_violation(
    domain: &Domain,
    txn: &mut dyn sealdb_kv::Transaction,
    db: &str,
    info: &TableInfo,
    values: &[Datum],
) -> Result<Option<FkViolation>> {
    if !sealdb_planner::core::foreign_key_checks() {
        return Ok(None);
    }
    let names = col_names(info);
    for fk in &info.foreign_keys {
        if fk.invalid {
            continue;
        }
        let Some(local): Option<Vec<usize>> = fk
            .cols
            .iter()
            .map(|c| names.iter().position(|n| n.eq_ignore_ascii_case(c)))
            .collect()
        else {
            continue;
        };
        let key_values: Vec<Datum> = local.iter().map(|&i| values[i].clone()).collect();
        if key_values.iter().any(Datum::is_null) {
            continue;
        }
        let parent_schema = fk.ref_schema.as_deref().unwrap_or(db);
        let Some(parent) = domain
            .infoschema()
            .table_by_name(parent_schema, &fk.ref_table)
            .cloned()
        else {
            continue;
        };
        let parent_names = col_names(&parent);
        let ref_cols: Vec<String> = if fk.ref_cols.is_empty() {
            parent
                .indices
                .iter()
                .find(|idx| idx.primary)
                .map(|idx| idx.columns.iter().map(|c| c.name.o().to_string()).collect())
                .unwrap_or_default()
        } else {
            fk.ref_cols.clone()
        };
        let Some(ref_idx): Option<Vec<usize>> = ref_cols
            .iter()
            .map(|c| parent_names.iter().position(|n| n.eq_ignore_ascii_case(c)))
            .collect()
        else {
            continue;
        };
        // Self-referential insert: the row being written can itself be the
        // parent row (`insert into t values (1, 1)` with fk(b) → id).
        let self_match = parent_schema.eq_ignore_ascii_case(db)
            && parent.name.o().eq_ignore_ascii_case(info.name.o())
            && ref_idx.iter().zip(&key_values).all(|(&i, value)| {
                let own = &values[i];
                !own.is_null()
                    && (own == value
                        || sealdb_expression::datum_sql_eq(own, value).unwrap_or(false))
            });
        // Fast path: TiDB requires the referenced columns to be an index
        // prefix of the parent table. Look the key up directly in that index
        // instead of scanning the whole parent table for every inserted row
        // (which made bulk INSERT ... SELECT into a child table O(n²)).
        let indexed = if self_match {
            Some(true)
        } else if parent.partition.is_none() {
            fk_parent_index_exists(txn, &parent, &ref_idx, &key_values)?
        } else {
            None
        };
        let exists = if indexed == Some(true) {
            true
        } else {
            let physical = sealdb_planner::core::prune_partitions(&parent, None);
            let parent_rows = crate::table_reader::scan_table_in_txn(
                txn,
                &parent,
                RowLock::None,
                LockWait::Block,
                &physical,
                None,
            )?;
            parent_rows.iter().any(|row| {
                ref_idx.iter().zip(&key_values).all(|(&i, value)| {
                    !row.values[i].is_null()
                        && (row.values[i] == *value
                            || sealdb_expression::datum_sql_eq(&row.values[i], value)
                                .unwrap_or(false))
                })
            })
        };
        if !exists {
            return Ok(Some((
                ERR_NO_REFERENCED_ROW_2,
                format!(
                    "Cannot add or update a child row: a foreign key constraint fails {}",
                    fk_failure_body(db, info, fk, parent.name.o())
                ),
            )));
        }
    }
    Ok(None)
}

/// Check whether `key_values` match a parent row through a covering index
/// prefix. Returns `None` when the parent has no suitable index, letting the
/// caller fall back to a full table scan.
fn fk_parent_index_exists(
    txn: &mut dyn Transaction,
    parent: &TableInfo,
    ref_idx: &[usize],
    key_values: &[Datum],
) -> Result<Option<bool>> {
    for index in &parent.indices {
        if index.where_clause.is_some() || index.columns.len() < ref_idx.len() {
            continue;
        }
        let matches_prefix = index
            .columns
            .iter()
            .take(ref_idx.len())
            .zip(ref_idx)
            .all(|(col, &off)| col.offset == off as i32 && col.length < 0);
        if !matches_prefix {
            continue;
        }
        if index.primary && parent.pk_is_handle {
            // A clustered integer primary key is the row handle, which has no
            // separate index entry.
            let handle = key_values.first().and_then(|value| match value {
                Datum::I64(v) | Datum::Year(v) => Some(*v),
                Datum::U64(v) => Some(*v as i64),
                _ => None,
            });
            let Some(handle) = handle else {
                continue;
            };
            let key = encode_row_key_with_handle(parent.id, handle);
            return Ok(Some(txn.get(key.as_bytes())?.is_some()));
        }
        let collations = parent.index_collations(index);
        let prefix =
            encode_index_seek_prefix_collated(parent.id, index.id, key_values, &collations);
        let end = next_prefix(prefix.as_bytes());
        let found = txn.scan_first(prefix.as_bytes(), &end)?.is_some();
        return Ok(Some(found));
    }
    Ok(None)
}

/// Parent-side FK check for one updated row (`1451`): if a key column that a
/// child references changes, no child row may still reference the old value.
pub(crate) fn fk_parent_violation(
    domain: &Domain,
    txn: &Arc<TxnHandle>,
    parent_db: &str,
    info: &TableInfo,
    old_values: &[Datum],
    new_values: &[Datum],
) -> Result<Option<FkViolation>> {
    if !sealdb_planner::core::foreign_key_checks() {
        return Ok(None);
    }
    let is = domain.infoschema();
    let names = col_names(info);
    for schema in is.all_schemas() {
        let db = schema.name.o().to_string();
        for child in is.schema_tables(&db) {
            for fk in &child.foreign_keys {
                if fk.invalid
                    || fk.on_update_cascade
                    || fk.on_update_set_null
                    || !fk.ref_table.eq_ignore_ascii_case(info.name.o())
                    || !fk
                        .ref_schema
                        .as_deref()
                        .unwrap_or(db.as_str())
                        .eq_ignore_ascii_case(parent_db)
                {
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
                let Some(parent_idx): Option<Vec<usize>> = ref_cols
                    .iter()
                    .map(|c| names.iter().position(|n| n.eq_ignore_ascii_case(c)))
                    .collect()
                else {
                    continue;
                };
                let old_key: Vec<Datum> =
                    parent_idx.iter().map(|&i| old_values[i].clone()).collect();
                let new_key: Vec<Datum> =
                    parent_idx.iter().map(|&i| new_values[i].clone()).collect();
                if old_key.iter().any(Datum::is_null) || old_key == new_key {
                    continue;
                }
                let child_names = col_names(child);
                let Some(child_idx): Option<Vec<usize>> = fk
                    .cols
                    .iter()
                    .map(|c| child_names.iter().position(|n| n.eq_ignore_ascii_case(c)))
                    .collect()
                else {
                    continue;
                };
                let physical = sealdb_planner::core::prune_partitions(child, None);
                let child_rows = scan_table(txn, child, RowLock::None, LockWait::Block, &physical)?;
                let referenced = child_rows.iter().any(|row| {
                    child_idx.iter().zip(&old_key).all(|(&i, value)| {
                        !row.values[i].is_null()
                            && (row.values[i] == *value
                                || sealdb_expression::datum_sql_eq(&row.values[i], value)
                                    .unwrap_or(false))
                    })
                });
                if referenced {
                    return Ok(Some((
                        sealdb_errno::ERR_ROW_IS_REFERENCED_2,
                        format!(
                            "Cannot delete or update a parent row: a foreign key constraint fails {}",
                            fk_failure_body(&db, child, fk, info.name.o())
                        ),
                    )));
                }
            }
        }
    }
    Ok(None)
}

/// Parent-side FK check for deleting a single row (`1451`), used by REPLACE
/// where the deleted rows are discovered per incoming row.
pub(crate) fn fk_parent_delete_violation(
    domain: &Domain,
    txn: &mut dyn Transaction,
    parent_db: &str,
    parent: &TableInfo,
    values: &[Datum],
) -> Result<Option<FkViolation>> {
    if !sealdb_planner::core::foreign_key_checks() {
        return Ok(None);
    }
    let is = domain.infoschema();
    let names = col_names(parent);
    for schema in is.all_schemas() {
        let db = schema.name.o().to_string();
        for child in is.schema_tables(&db) {
            for fk in &child.foreign_keys {
                if fk.invalid
                    || fk.on_delete_cascade
                    || fk.on_delete_set_null
                    || !fk.ref_table.eq_ignore_ascii_case(parent.name.o())
                    || !fk
                        .ref_schema
                        .as_deref()
                        .unwrap_or(db.as_str())
                        .eq_ignore_ascii_case(parent_db)
                {
                    continue;
                }
                let ref_cols: Vec<String> = if fk.ref_cols.is_empty() {
                    parent
                        .indices
                        .iter()
                        .find(|idx| idx.primary)
                        .map(|idx| idx.columns.iter().map(|c| c.name.o().to_string()).collect())
                        .unwrap_or_default()
                } else {
                    fk.ref_cols.clone()
                };
                let Some(parent_idx): Option<Vec<usize>> = ref_cols
                    .iter()
                    .map(|c| names.iter().position(|n| n.eq_ignore_ascii_case(c)))
                    .collect()
                else {
                    continue;
                };
                let key: Vec<Datum> = parent_idx.iter().map(|&i| values[i].clone()).collect();
                if key.iter().any(Datum::is_null) {
                    continue;
                }
                let child_names = col_names(child);
                let Some(child_idx): Option<Vec<usize>> = fk
                    .cols
                    .iter()
                    .map(|c| child_names.iter().position(|n| n.eq_ignore_ascii_case(c)))
                    .collect()
                else {
                    continue;
                };
                let physical = sealdb_planner::core::prune_partitions(child, None);
                let child_rows = crate::table_reader::scan_table_in_txn(
                    txn,
                    child,
                    RowLock::None,
                    LockWait::Block,
                    &physical,
                    None,
                )?;
                let referenced = child_rows.iter().any(|row| {
                    if child.id == parent.id && row.values == values {
                        return false;
                    }
                    child_idx.iter().zip(&key).all(|(&i, value)| {
                        !row.values[i].is_null()
                            && (row.values[i] == *value
                                || sealdb_expression::datum_sql_eq(&row.values[i], value)
                                    .unwrap_or(false))
                    })
                });
                if referenced {
                    return Ok(Some((
                        sealdb_errno::ERR_ROW_IS_REFERENCED_2,
                        format!(
                            "Cannot delete or update a parent row: a foreign key constraint fails {}",
                            fk_failure_body(&db, child, fk, parent.name.o())
                        ),
                    )));
                }
            }
        }
    }
    Ok(None)
}

/// `UPDATE IGNORE` drops the offending row instead of failing: child-side
/// violations warn (`1452`), parent-side ones are skipped silently (TiDB does
/// not surface a warning for the referenced-row check).
/// TiDB CHECK constraint enforcement for one row. Returns `Ok(true)` when an
/// `INSERT IGNORE` / `UPDATE IGNORE` row must be skipped (a 3819 warning).
pub(crate) fn enforce_check_constraints(
    info: &TableInfo,
    values: &[Datum],
    ignore: bool,
) -> Result<bool> {
    if info.checks.is_empty() || !sealdb_meta::enable_check_constraint() {
        return Ok(false);
    }
    let names = col_names(info);
    for check in &info.checks {
        if !check.enforced {
            continue;
        }
        let Ok(expr) = sealdb_parser::sqlparser_bridge::lower::parse_expr(&check.expr) else {
            continue;
        };
        let Ok(datum) = eval_expr_with_row(&expr, &names, values) else {
            continue;
        };
        if truthy(&datum) != Some(false) {
            continue;
        }
        let message = format!("Check constraint '{}' is violated.", check.name);
        if !ignore {
            return Err(Error::new(ERR_CHECK_CONSTRAINT_VIOLATED, message));
        }
        sealdb_expression::note_warning(ERR_CHECK_CONSTRAINT_VIOLATED, message);
        return Ok(true);
    }
    Ok(false)
}

pub(crate) fn apply_fk_outcome(violation: Option<FkViolation>, ignore: bool) -> Result<bool> {
    let Some((code, message)) = violation else {
        return Ok(false);
    };
    if !ignore {
        return Err(Error::new(code, message));
    }
    if code == ERR_NO_REFERENCED_ROW_2 {
        sealdb_expression::note_warning(code, message);
    }
    Ok(true)
}

/// Coerce each assigned value to its target column's type, exactly like an
/// INSERT would (temporal/enum/float-range checks).
fn cast_assigned_values(
    assignments: &[Assignment],
    info: &TableInfo,
    schema: &[String],
    values: &mut [Datum],
) -> Result<()> {
    for item in assignments {
        let idx = find_schema_index(schema, item.table.as_deref(), &item.column)?;
        if let Some(col) = info.columns.get(idx) {
            values[idx] = crate::insert::cast_for_column(&values[idx], col)?;
        }
    }
    Ok(())
}

/// Two-table variant: an assignment's column slot lives on the left or the
/// right side of the joined schema.
#[allow(clippy::too_many_arguments)]
fn cast_joined_assigned_values(
    assignments: &[Assignment],
    schema: &[String],
    left_width: usize,
    left_info: Option<&TableInfo>,
    right_info: Option<&TableInfo>,
    left_values: &mut Option<Vec<Datum>>,
    right_values: &mut Option<Vec<Datum>>,
) -> Result<()> {
    for item in assignments {
        let idx = find_schema_index(schema, item.table.as_deref(), &item.column)?;
        if idx < left_width {
            if let (Some(info), Some(values)) = (left_info, left_values.as_mut())
                && let Some(col) = info.columns.get(idx)
            {
                let casted = crate::insert::cast_for_column(&values[idx], col)?;
                values[idx] = casted;
            }
        } else if let (Some(info), Some(values)) = (right_info, right_values.as_mut()) {
            let slot = idx - left_width;
            if let Some(col) = info.columns.get(slot) {
                let casted = crate::insert::cast_for_column(&values[slot], col)?;
                values[slot] = casted;
            }
        }
    }
    Ok(())
}

/// Derived / comma-rewritten sides are readable but not updatable targets:
/// assigning to one is TiDB 1288 (`The target table b of the UPDATE is not
/// updatable`).
fn reject_derived_assignments(
    assignments: &[Assignment],
    tables: &[(&str, &TableInfo, usize)],
    schema: &[String],
    derived: &[String],
) -> Result<()> {
    for item in assignments {
        let idx = find_schema_index(schema, item.table.as_deref(), &item.column)?;
        let owner = tables
            .iter()
            .find(|(_, info, offset)| idx >= *offset && idx < *offset + info.columns.len());
        // A schema-qualified assignment (`db.t.a=…`) can only target the base
        // table, never a derived-table alias that happens to share its name.
        let schema_qualified = item
            .table
            .as_deref()
            .is_some_and(|table| table.contains('.'));
        let target = match owner {
            // The comma-UPDATE rewrite flattens a simple derived side into an
            // alias of its base table, so `tables` still carries a real
            // `TableInfo` for it; the alias remains a derived target (1288).
            Some((alias, info, _)) => (info.is_view()
                || (!schema_qualified
                    && derived.iter().any(|name| name.eq_ignore_ascii_case(alias))))
            .then(|| (*alias).to_string()),
            // Derived/CTE sides have no TableInfo entry, so recover the arm
            // alias from the qualified schema label (`t.a`).
            None => schema.get(idx).and_then(|label| {
                let qualifier = label.rsplit_once('.').map(|(q, _)| q)?;
                let short = qualifier.rsplit('.').next().unwrap_or(qualifier);
                derived
                    .iter()
                    .find(|name| name.eq_ignore_ascii_case(short))
                    .cloned()
            }),
        };
        if let Some(alias) = target {
            return Err(Error::new(
                ERR_NON_UPDATABLE_TABLE,
                format!("The target table {alias} of the UPDATE is not updatable"),
            ));
        }
    }
    Ok(())
}

/// TiDB `CheckUpdateList` (1706): when one physical table is updated through
/// several aliases, updating its primary-key or partition-key column through
/// any of them is rejected, because the aliases address the same rows.
fn check_multi_update_key(
    tables: &[(&str, &TableInfo, usize)],
    assignments: &[Assignment],
    schema: &[String],
) -> Result<()> {
    let mut flags = vec![(false, false, false); tables.len()];
    for item in assignments {
        let idx = find_schema_index(schema, item.table.as_deref(), &item.column)?;
        let Some(pos) = tables
            .iter()
            .position(|(_, info, offset)| idx >= *offset && idx < *offset + info.columns.len())
        else {
            continue;
        };
        let (alias, info, offset) = tables[pos];
        let col = &info.columns[idx - offset];
        let name = col.name.o();
        flags[pos].0 = true;
        if info.indices.iter().filter(|i| i.primary).any(|i| {
            i.columns
                .iter()
                .any(|c| c.name.o().eq_ignore_ascii_case(name))
        }) {
            flags[pos].1 = true;
        }
        if let Some(part) = &info.partition
            && part
                .columns
                .iter()
                .any(|c| c.o().eq_ignore_ascii_case(name))
        {
            flags[pos].2 = true;
        }
        let _ = alias;
    }
    let mut seen: HashMap<i64, (String, bool, bool)> = HashMap::new();
    for ((alias, info, _), (updated, pk, part)) in tables.iter().zip(flags.iter()) {
        if !updated {
            continue;
        }
        match seen.get(&info.id) {
            Some((other, other_pk, other_part)) => {
                if *other_pk || *pk || *other_part || *part {
                    return Err(Error::new(
                        ERR_MULTI_UPDATE_KEY_CONFLICT,
                        format!(
                            "Primary key/partition key update is not allowed since the table is updated both as '{other}' and '{alias}'."
                        ),
                    ));
                }
            }
            None => {
                seen.insert(info.id, (alias.to_string(), *pk, *part));
            }
        }
    }
    Ok(())
}

/// `DEFAULT` target of an assignment: `Some(None)` for the bare keyword,
/// `Some(Some((table, column)))` for `DEFAULT(col)`, `None` for a plain value.
fn default_target(expr: &ExprNode) -> Option<Option<(Option<String>, String)>> {
    match expr {
        ExprNode::Column(c)
            if c.schema.is_none()
                && c.table.is_none()
                && c.name.eq_ignore_ascii_case("default") =>
        {
            Some(None)
        }
        ExprNode::Func(f) if f.name.eq_ignore_ascii_case("default") && f.args.len() == 1 => {
            match &f.args[0] {
                ExprNode::Column(c) => Some(Some((
                    c.table.clone().or_else(|| c.schema.clone()),
                    c.name.clone(),
                ))),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Resolve TiDB's `SET c = DEFAULT` / `SET c = DEFAULT(x)` and enforce the
/// generated-column write guard (3105): a generated column may only be
/// assigned the bare `DEFAULT` or `DEFAULT(itself)`, both of which mean
/// "recompute from the base columns".
fn resolve_default_assignments(
    list: &[Assignment],
    tables: &[(&str, &TableInfo, usize)],
    schema: &[String],
) -> Result<Vec<Assignment>> {
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let idx = find_schema_index(schema, item.table.as_deref(), &item.column)?;
        let owner = tables
            .iter()
            .find(|(_, info, offset)| idx >= *offset && idx < *offset + info.columns.len());
        let Some((alias, info, offset)) = owner else {
            out.push(item.clone());
            continue;
        };
        let col = &info.columns[idx - offset];
        let generated = col.generated_expr.is_some();
        let target = default_target(&item.expr);
        let generated_error = || {
            Error::new(
                ERR_NON_DEFAULT_VALUE_FOR_GENERATED_COLUMN,
                format!(
                    "The value specified for generated column '{}' in table '{}' is not allowed.",
                    col.name.o(),
                    info.name.o()
                ),
            )
        };
        match (generated, target) {
            (false, Some(None)) => out.push(Assignment {
                table: item.table.clone(),
                column: item.column.clone(),
                expr: ExprNode::Value(ValueExpr {
                    datum: crate::insert::column_default_value(col)?,
                }),
            }),
            (false, Some(Some((table, name)))) => {
                let source = find_default_column(info, table.as_deref(), &name)?;
                out.push(Assignment {
                    table: item.table.clone(),
                    column: item.column.clone(),
                    expr: ExprNode::Value(ValueExpr {
                        datum: crate::insert::column_default_value(source)?,
                    }),
                });
            }
            (false, None) => out.push(item.clone()),
            // `SET gen_col = DEFAULT` / `SET gen_col = DEFAULT(gen_col)`:
            // drop the assignment so `fill_generated_columns` recomputes it.
            (true, Some(None)) => {}
            (true, Some(Some((table, name))))
                if name.eq_ignore_ascii_case(col.name.o())
                    && table
                        .as_deref()
                        .is_none_or(|t| t.eq_ignore_ascii_case(alias)) => {}
            (true, _) => return Err(generated_error()),
        }
    }
    Ok(out)
}

fn find_default_column<'a>(
    info: &'a TableInfo,
    table: Option<&str>,
    name: &str,
) -> Result<&'a ColumnInfo> {
    if let Some(table) = table
        && !table.eq_ignore_ascii_case(info.name.o())
        && !table
            .rsplit_once('.')
            .is_some_and(|(_, bare)| bare.eq_ignore_ascii_case(info.name.o()))
    {
        return Err(Error::new(
            ERR_BAD_FIELD,
            format!("Unknown column '{name}' in 'field list'"),
        ));
    }
    info.columns
        .iter()
        .find(|c| c.name.o().eq_ignore_ascii_case(name))
        .ok_or_else(|| {
            Error::new(
                ERR_BAD_FIELD,
                format!("Unknown column '{name}' in 'field list'"),
            )
        })
}

/// Locate `table.column` (or unique unqualified `column`) in a join/table schema.
fn find_schema_index(schema: &[String], table: Option<&str>, column: &str) -> Result<usize> {
    let mut found = None;
    for (i, name) in schema.iter().enumerate() {
        if !column_matches(name, table, column) {
            continue;
        }
        if found.is_some() && table.is_none() {
            return Err(Error::new(
                ERR_BAD_FIELD,
                format!("Column '{column}' in 'field list' is ambiguous"),
            ));
        }
        found = Some(i);
    }
    found.ok_or_else(|| {
        Error::new(
            ERR_BAD_FIELD,
            format!("Unknown column '{column}' in 'field list'"),
        )
    })
}

fn column_matches(schema_name: &str, table: Option<&str>, column: &str) -> bool {
    let (qual, name) = match schema_name.rsplit_once('.') {
        Some((t, c)) => (Some(t), c),
        None => (None, schema_name),
    };
    let name_ok = name.eq_ignore_ascii_case(column) || schema_name.eq_ignore_ascii_case(column);
    match table {
        Some(wanted) => {
            if !name_ok {
                return false;
            }
            let qualified = format!("{wanted}.{column}");
            if schema_name.eq_ignore_ascii_case(&qualified) {
                return true;
            }
            // `db.t` labels keep the database so a cross-schema join can tell
            // same-named tables apart; a plain table name still binds either.
            let Some(qual) = qual else { return false };
            let (qual_schema, qual_table) = match qual.rsplit_once('.') {
                Some((schema, table)) => (Some(schema), table),
                None => (None, qual),
            };
            qual.eq_ignore_ascii_case(wanted)
                || qual_table.eq_ignore_ascii_case(wanted)
                || qual_schema.is_some_and(|schema| schema.eq_ignore_ascii_case(wanted))
        }
        None => name_ok,
    }
}

/// `NOT NULL` columns reject an explicit NULL assignment (`1048`); under
/// `UPDATE IGNORE` the row keeps the type's zero value with a warning.
fn reject_null_not_null(
    info: &sealdb_meta::TableInfo,
    values: &mut [Datum],
    ignore: bool,
) -> Result<()> {
    for (col, value) in info.columns.iter().zip(values.iter_mut()) {
        if value.is_null() && col.field_type.flag & sealdb_types::field_type::NOT_NULL_FLAG != 0 {
            let msg = format!("Column '{}' cannot be null", col.name.o());
            let strict = sealdb_expression::sql_mode_flag("STRICT_TRANS_TABLES")
                || sealdb_expression::sql_mode_flag("STRICT_ALL_TABLES");
            if !sealdb_expression::strict_not_null_check() {
                *value = crate::insert::implicit_zero(&col.field_type);
            } else if ignore || !strict {
                sealdb_expression::note_warning(ERR_BAD_NULL, msg);
                *value = crate::insert::implicit_zero(&col.field_type);
            } else {
                return Err(Error::new(ERR_BAD_NULL, msg));
            }
        }
    }
    Ok(())
}

/// Resolve `tbl PARTITION (p1, p2)` names to physical ids (empty = all).
pub(crate) fn resolve_partition_ids(info: &TableInfo, names: &[String]) -> Result<Vec<i64>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let Some(part) = info.partition.as_ref() else {
        return Err(Error::new(
            1747,
            "PARTITION () clause on non partitioned table",
        ));
    };
    let mut ids = Vec::with_capacity(names.len());
    for name in names {
        let found = part
            .definitions
            .iter()
            .find(|def| def.name.o().eq_ignore_ascii_case(name))
            .map(|def| def.id);
        let Some(id) = found else {
            return Err(Error::new(
                ERR_UNKNOWN_PARTITION,
                format!("Unknown partition '{name}' in table '{}'", info.name.o()),
            ));
        };
        ids.push(id);
    }
    Ok(ids)
}

/// Enforce `PARTITION (…)` targeting and partition-routing failures for the
/// post-update row: `UPDATE IGNORE` warns and skips (`1526` / `1748`).
fn check_partition_target(
    info: &TableInfo,
    new_values: &[Datum],
    targets: &[i64],
    ignore: bool,
) -> Result<bool> {
    let located = locate_partition_for_row(info, new_values);
    let target = match located {
        Ok(id) => id,
        Err(e) if ignore && e.code == ERR_NO_PARTITION_FOR_GIVEN_VALUE => {
            sealdb_expression::note_warning(e.code, e.message);
            return Ok(false);
        }
        Err(e) => return Err(e),
    };
    if targets.is_empty() || targets.contains(&target) {
        return Ok(true);
    }
    if ignore {
        sealdb_expression::note_warning(
            ERR_ROW_DOES_NOT_MATCH_GIVEN_PARTITION_SET,
            "Found a row not matching the given partition set".to_string(),
        );
        return Ok(false);
    }
    Err(Error::new(
        ERR_ROW_DOES_NOT_MATCH_GIVEN_PARTITION_SET,
        "Found a row not matching the given partition set",
    ))
}

/// Reject an UPDATE that would collide with a unique index: compare every
/// planned new row against the other rows (final state, so intra-statement
/// swaps are allowed only when no two rows end up equal).
fn validate_update_uniqueness(
    info: &TableInfo,
    snapshot: &[ScannedRow],
    plans: &[(ScannedRow, Vec<Datum>)],
    ignore: bool,
) -> Result<Vec<bool>> {
    // Hash the unique keys instead of comparing every planned row against
    // every other row and every snapshot row (O(n²), which made bulk UPDATE
    // on a 32k-row table spin indefinitely). Multi-valued unique indexes keep
    // the pairwise fallback because their conflict is element-set overlap.
    let fast_ok = info
        .indices
        .iter()
        .filter(|idx| idx.unique)
        .all(|idx| !crate::insert::index_has_multi_valued(info, idx));
    if fast_ok {
        return validate_update_uniqueness_fast(info, snapshot, plans, ignore);
    }
    // `keep[i]` is false for rows skipped by `UPDATE IGNORE`.
    let mut keep = vec![true; plans.len()];
    for i in 0..plans.len() {
        if !keep[i] {
            continue;
        }
        let new_values = &plans[i].1;
        for j in (i + 1)..plans.len() {
            if !keep[j] {
                continue;
            }
            if let Some(idx) = crate::insert::index_conflict(info, new_values, &plans[j].1) {
                if ignore {
                    sealdb_expression::note_warning(
                        crate::insert::duplicate_error(info, idx, &plans[j].1).code,
                        crate::insert::duplicate_error(info, idx, &plans[j].1).message,
                    );
                    keep[j] = false;
                } else {
                    return Err(crate::insert::duplicate_error(info, idx, new_values));
                }
            }
        }
        for existing in snapshot {
            let same_row = existing.handle == plans[i].0.handle
                && existing.physical_id == plans[i].0.physical_id;
            let also_updated = plans
                .iter()
                .any(|(p, _)| p.handle == existing.handle && p.physical_id == existing.physical_id);
            if same_row || also_updated {
                continue;
            }
            if let Some(idx) = crate::insert::index_conflict(info, &existing.values, new_values) {
                if ignore {
                    let err = crate::insert::duplicate_error(info, idx, new_values);
                    sealdb_expression::note_warning(err.code, err.message);
                    keep[i] = false;
                    break;
                }
                return Err(crate::insert::duplicate_error(info, idx, new_values));
            }
        }
    }
    Ok(keep)
}

fn validate_update_uniqueness_fast(
    info: &TableInfo,
    snapshot: &[ScannedRow],
    plans: &[(ScannedRow, Vec<Datum>)],
    ignore: bool,
) -> Result<Vec<bool>> {
    let unique_indices: Vec<usize> = info
        .indices
        .iter()
        .enumerate()
        .filter(|(_, idx)| idx.unique)
        .map(|(i, _)| i)
        .collect();
    if unique_indices.is_empty() || plans.is_empty() {
        return Ok(vec![true; plans.len()]);
    }
    let mut keep = vec![true; plans.len()];
    let mut plan_tokens: Vec<Vec<(usize, String)>> = Vec::with_capacity(plans.len());
    for (_, values) in plans {
        let mut tokens = Vec::new();
        for &idx in &unique_indices {
            if let Some(token) = crate::insert::unique_index_token(info, &info.indices[idx], values)
            {
                tokens.push((idx, token));
            }
        }
        plan_tokens.push(tokens);
    }
    // Bucket planned row indexes by unique key token, keeping ascending row
    // order so the first conflicting later row matches the pairwise loop.
    let mut buckets: HashMap<(usize, String), Vec<usize>> = HashMap::new();
    for (i, tokens) in plan_tokens.iter().enumerate() {
        for (idx, token) in tokens {
            buckets.entry((*idx, token.clone())).or_default().push(i);
        }
    }
    // Rows not touched by this statement keep their old unique keys for the
    // whole statement. Updated rows are applied in order, so at row i the
    // old versions of later planned rows (j > i) still exist and conflict,
    // even when the final state would be unique (`id = id + 1`).
    let updated_rows: HashMap<(i64, i64), usize> = plans
        .iter()
        .enumerate()
        .map(|(i, (scanned, _))| ((scanned.physical_id, scanned.handle), i))
        .collect();
    let mut snapshot_keys: HashSet<(usize, String)> = HashSet::new();
    let mut old_plan_buckets: HashMap<(usize, String), Vec<usize>> = HashMap::new();
    for row in snapshot {
        let plan_idx = updated_rows.get(&(row.physical_id, row.handle)).copied();
        for &idx in &unique_indices {
            if let Some(token) =
                crate::insert::unique_index_token(info, &info.indices[idx], &row.values)
            {
                match plan_idx {
                    Some(plan_idx) => old_plan_buckets
                        .entry((idx, token))
                        .or_default()
                        .push(plan_idx),
                    None => {
                        snapshot_keys.insert((idx, token));
                    }
                }
            }
        }
    }
    for bucket in old_plan_buckets.values_mut() {
        bucket.sort_unstable();
    }
    for i in 0..plans.len() {
        if !keep[i] {
            continue;
        }
        // A later row has not been updated yet, so its old unique key is still
        // present when row i is written.
        for (idx, token) in &plan_tokens[i] {
            let Some(rows) = old_plan_buckets.get(&(*idx, token.clone())) else {
                continue;
            };
            let start = rows.partition_point(|&row| row <= i);
            if start < rows.len() {
                if ignore {
                    let err = crate::insert::duplicate_error(info, *idx, &plans[i].1);
                    sealdb_expression::note_warning(err.code, err.message);
                    keep[i] = false;
                    break;
                }
                return Err(crate::insert::duplicate_error(info, *idx, &plans[i].1));
            }
        }
        if !keep[i] {
            continue;
        }
        // In pairwise order, row i first checks every later planned row j,
        // noting each `UPDATE IGNORE` conflict in ascending j order.
        let mut after = i;
        loop {
            let mut best: Option<(usize, usize)> = None;
            for (idx, token) in &plan_tokens[i] {
                let Some(rows) = buckets.get(&(*idx, token.clone())) else {
                    continue;
                };
                let start = rows.partition_point(|&row| row <= after);
                if let Some(&j) = rows[start..].iter().find(|&&row| keep[row])
                    && best.is_none_or(|(best_j, _)| j < best_j)
                {
                    best = Some((j, *idx));
                }
            }
            let Some((j, idx)) = best else {
                break;
            };
            if ignore {
                let err = crate::insert::duplicate_error(info, idx, &plans[j].1);
                sealdb_expression::note_warning(err.code, err.message);
                keep[j] = false;
                after = j;
            } else {
                return Err(crate::insert::duplicate_error(info, idx, &plans[i].1));
            }
        }
        for (idx, token) in &plan_tokens[i] {
            if snapshot_keys.contains(&(*idx, token.clone())) {
                if ignore {
                    let err = crate::insert::duplicate_error(info, *idx, &plans[i].1);
                    sealdb_expression::note_warning(err.code, err.message);
                    keep[i] = false;
                    break;
                }
                return Err(crate::insert::duplicate_error(info, *idx, &plans[i].1));
            }
        }
    }
    Ok(keep)
}

/// TiDB rejects a numeric predicate constant with trailing garbage (`'2a'`) in
/// strict DML (`1292`); under `IGNORE` it warns (once per conversion).
pub(crate) fn enforce_truncating_comparisons(
    info: &TableInfo,
    filter: Option<&sealdb_parser::ast::ExprNode>,
    ignore: bool,
) -> Result<()> {
    let Some(filter) = filter else {
        return Ok(());
    };
    let mut messages = Vec::new();
    if matches!(
        filter,
        sealdb_parser::ast::ExprNode::Value(_)
            | sealdb_parser::ast::ExprNode::Func(_)
            | sealdb_parser::ast::ExprNode::Cast(_)
    ) {
        if let Some(message) = standalone_truthiness_truncation(filter) {
            messages.push(message);
        }
    } else {
        collect_truncating(info, filter, &mut messages);
    }
    // TiDB only reports the 1292 in strict DML: a non-strict session compares
    // the truncated value silently (`update sc set a = 4 where a > '1x'`).
    if !ignore
        && !(sealdb_expression::sql_mode_flag("STRICT_TRANS_TABLES")
            || sealdb_expression::sql_mode_flag("STRICT_ALL_TABLES"))
    {
        return Ok(());
    }
    for message in messages {
        if ignore {
            sealdb_expression::note_warning(
                sealdb_errno::ERR_TRUNCATED_WRONG_VALUE,
                message.clone(),
            );
            sealdb_expression::note_warning(sealdb_errno::ERR_TRUNCATED_WRONG_VALUE, message);
        } else {
            return Err(Error::new(sealdb_errno::ERR_TRUNCATED_WRONG_VALUE, message));
        }
    }
    Ok(())
}

fn collect_truncating(
    info: &TableInfo,
    expr: &sealdb_parser::ast::ExprNode,
    out: &mut Vec<String>,
) {
    use sealdb_parser::ast::ExprNode;
    use sealdb_parser::opcode::Op;
    match expr {
        ExprNode::Binary(bin) => {
            if matches!(
                bin.op,
                Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge | Op::NullSafeEq
            ) && let Some(message) = truncating_pair(info, &bin.left, &bin.right)
            {
                out.push(message);
            }
            collect_truncating(info, &bin.left, out);
            collect_truncating(info, &bin.right, out);
        }
        ExprNode::Unary(unary) => collect_truncating(info, &unary.expr, out),
        ExprNode::Func(func) => {
            for arg in &func.args {
                collect_truncating(info, arg, out);
            }
        }
        ExprNode::Cast(cast) => collect_truncating(info, &cast.expr, out),
        ExprNode::InList(list) => {
            for item in &list.list {
                collect_truncating(info, item, out);
            }
        }
        _ => {}
    }
}

/// A standalone string predicate is coerced to DOUBLE for its truth value;
/// strict DML rejects any non-null result that is not a number (1292),
/// including `from_base64('')` (empty string) but not `from_base64('xx')`
/// (NULL).
fn standalone_truthiness_truncation(expr: &sealdb_parser::ast::ExprNode) -> Option<String> {
    let evaluated = if let sealdb_parser::ast::ExprNode::Value(value) = expr {
        Some(value.datum.clone())
    } else {
        sealdb_expression::eval_expr(expr).ok()
    }?;
    if evaluated.is_null() {
        return None;
    }
    match &evaluated {
        Datum::Bytes(bytes) | Datum::Bit(bytes) => {
            let text = String::from_utf8_lossy(bytes);
            if text.trim().parse::<f64>().is_err() {
                Some(format!("Truncated incorrect DOUBLE value: '{text}'"))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn truncating_pair(
    info: &TableInfo,
    left: &sealdb_parser::ast::ExprNode,
    right: &sealdb_parser::ast::ExprNode,
) -> Option<String> {
    use sealdb_parser::ast::ExprNode;
    let string_of = |expr: &ExprNode| match expr {
        ExprNode::Value(v) => match &v.datum {
            Datum::Bytes(b) => Some(String::from_utf8_lossy(b).into_owned()),
            _ => None,
        },
        _ => None,
    };
    let is_numeric_column = |expr: &ExprNode| match expr {
        ExprNode::Column(c) => info
            .columns
            .iter()
            .find(|col| col.name.o().eq_ignore_ascii_case(&c.name))
            .is_some_and(|col| {
                matches!(
                    col.field_type.eval_type(),
                    sealdb_types::field_type::EvalType::Int
                        | sealdb_types::field_type::EvalType::Real
                )
            }),
        _ => false,
    };
    let (string, column_side) = if is_numeric_column(left) {
        (string_of(right)?, true)
    } else if is_numeric_column(right) {
        (string_of(left)?, true)
    } else {
        return None;
    };
    if !column_side || !has_truncating_numeric_prefix(&string) {
        return None;
    }
    Some(format!("Truncated incorrect DOUBLE value: '{string}'"))
}

/// True when the text starts with a number but continues with non-numeric junk.
fn has_truncating_numeric_prefix(text: &str) -> bool {
    let trimmed = text.trim();
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        i += 1;
    }
    let digits_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == digits_start {
        return false;
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
    }
    i < bytes.len()
}

/// Child tables whose foreign key references `parent`, with the parent's
/// schema resolved the way the FK was declared. Invalid constraints (created
/// while `tidb_enable_foreign_key` was OFF) are not enforced.
fn cascade_targets(
    domain: &Domain,
    parent_db: &str,
    parent: &TableInfo,
) -> Vec<(String, TableInfo, sealdb_meta::ForeignKeyInfo)> {
    let is = domain.infoschema();
    let mut out = Vec::new();
    for schema in is.all_schemas() {
        let db = schema.name.o().to_string();
        for child in is.schema_tables(&db) {
            for fk in &child.foreign_keys {
                if fk.invalid {
                    continue;
                }
                if fk.ref_table.eq_ignore_ascii_case(parent.name.o())
                    && fk
                        .ref_schema
                        .as_deref()
                        .unwrap_or(&db)
                        .eq_ignore_ascii_case(parent_db)
                {
                    out.push((db.clone(), child.clone(), fk.clone()));
                }
            }
        }
    }
    out
}

/// Columns of `table` named by `cols`, in order.
fn column_positions(table: &TableInfo, cols: &[String]) -> Option<Vec<usize>> {
    let names = col_names(table);
    cols.iter()
        .map(|c| names.iter().position(|n| n.eq_ignore_ascii_case(c)))
        .collect()
}

/// Referenced columns of `fk` on the parent table (PRIMARY KEY when omitted).
fn fk_parent_columns(fk: &sealdb_meta::ForeignKeyInfo, parent: &TableInfo) -> Vec<String> {
    if !fk.ref_cols.is_empty() {
        return fk.ref_cols.clone();
    }
    parent
        .indices
        .iter()
        .find(|idx| idx.primary)
        .map(|idx| idx.columns.iter().map(|c| c.name.o().to_string()).collect())
        .unwrap_or_default()
}

fn key_matches(row_values: &[Datum], columns: &[usize], key: &[Datum]) -> bool {
    columns.iter().zip(key).all(|(&i, want)| {
        !row_values[i].is_null()
            && (row_values[i] == *want
                || sealdb_expression::datum_sql_eq(&row_values[i], want).unwrap_or(false))
    })
}

/// `ON UPDATE CASCADE` / `ON UPDATE SET NULL` for a whole statement's row changes:
/// scans each child table once and matches all old parent keys via a hash
/// map, so a bulk parent update does not rescan the child table per row.
pub(crate) fn apply_update_cascades_batch(
    txn: &mut dyn Transaction,
    domain: &Domain,
    parent_db: &str,
    parent: &TableInfo,
    updates: &[(&[Datum], &[Datum])],
) -> Result<()> {
    apply_update_cascades_pairs(txn, domain, parent_db, parent, updates, 0)
}

/// Hash token for a foreign-key tuple; `None` when any column is NULL
/// (NULL never matches in a foreign-key check).
fn fk_key_token(row_values: &[Datum], columns: &[usize]) -> Option<String> {
    let mut token = String::new();
    for (n, &i) in columns.iter().enumerate() {
        let value = &row_values[i];
        if value.is_null() {
            return None;
        }
        if n > 0 {
            token.push('\u{1f}');
        }
        token.push_str(&sealdb_statistics::datum_key(value));
    }
    Some(token)
}

fn apply_update_cascades_pairs(
    txn: &mut dyn Transaction,
    domain: &Domain,
    parent_db: &str,
    parent: &TableInfo,
    updates: &[(&[Datum], &[Datum])],
    depth: usize,
) -> Result<()> {
    if !sealdb_planner::core::foreign_key_checks() || depth > 32 {
        return Ok(());
    }
    for (child_db, child, fk) in cascade_targets(domain, parent_db, parent) {
        if !fk.on_update_cascade && !fk.on_update_set_null {
            continue;
        }
        let ref_cols = fk_parent_columns(&fk, parent);
        let (Some(parent_idx), Some(child_idx)) = (
            column_positions(parent, &ref_cols),
            column_positions(&child, &fk.cols),
        ) else {
            continue;
        };
        let mut mapping: HashMap<String, Vec<Datum>> = HashMap::new();
        for (old_values, new_values) in updates {
            let old_key: Vec<Datum> = parent_idx.iter().map(|&i| old_values[i].clone()).collect();
            let new_key: Vec<Datum> = parent_idx.iter().map(|&i| new_values[i].clone()).collect();
            if old_key == new_key || old_key.iter().any(Datum::is_null) {
                continue;
            }
            let mut token = String::new();
            for (n, value) in old_key.iter().enumerate() {
                if n > 0 {
                    token.push('\u{1f}');
                }
                token.push_str(&sealdb_statistics::datum_key(value));
            }
            mapping.insert(token, new_key);
        }
        if mapping.is_empty() {
            continue;
        }
        let physical = sealdb_planner::core::prune_partitions(&child, None);
        let rows = crate::table_reader::scan_table_in_txn(
            txn,
            &child,
            RowLock::None,
            LockWait::Block,
            &physical,
            None,
        )?;
        let mut child_updates: Vec<(Vec<Datum>, Vec<Datum>)> = Vec::new();
        for row in rows {
            // TiDB's Foreign_Key_Cascade executor tracks referenced rows in
            // the statement memory tracker; charge both matched and inspected
            // rows so a tight tidb_mem_quota_query cancels with 8175.
            sealdb_expression::consume_query_mem(
                sealdb_expression::row_mem_size(&row.values) + 512,
            )?;
            let Some(token) = fk_key_token(&row.values, &child_idx) else {
                continue;
            };
            let Some(new_key) = mapping.get(&token) else {
                continue;
            };
            let mut updated = row.values.clone();
            if fk.on_update_set_null {
                for &i in &child_idx {
                    updated[i] = Datum::Null;
                }
            } else {
                for (&i, value) in child_idx.iter().zip(new_key.iter()) {
                    updated[i] = value.clone();
                }
            }
            apply_row_update(txn, &child, &row, updated.clone())?;
            child_updates.push((row.values, updated));
        }
        if !child_updates.is_empty() {
            let child_pairs: Vec<(&[Datum], &[Datum])> = child_updates
                .iter()
                .map(|(old, new)| (old.as_slice(), new.as_slice()))
                .collect();
            apply_update_cascades_pairs(txn, domain, &child_db, &child, &child_pairs, depth + 1)?;
        }
    }
    Ok(())
}

/// `ON DELETE CASCADE` / `ON DELETE SET NULL`: deleting a parent row deletes
/// the child rows that reference it (recursively) or clears their key.
pub(crate) fn apply_delete_cascades(
    txn: &mut dyn Transaction,
    domain: &Domain,
    parent_db: &str,
    parent: &TableInfo,
    values: &[Datum],
) -> Result<()> {
    if !sealdb_planner::core::foreign_key_checks() {
        return Ok(());
    }
    for (child_db, child, fk) in cascade_targets(domain, parent_db, parent) {
        if !fk.on_delete_cascade && !fk.on_delete_set_null {
            continue;
        }
        let ref_cols = fk_parent_columns(&fk, parent);
        let (Some(parent_idx), Some(child_idx)) = (
            column_positions(parent, &ref_cols),
            column_positions(&child, &fk.cols),
        ) else {
            continue;
        };
        let key: Vec<Datum> = parent_idx.iter().map(|&i| values[i].clone()).collect();
        if key.iter().any(Datum::is_null) {
            continue;
        }
        let physical = sealdb_planner::core::prune_partitions(&child, None);
        let rows = crate::table_reader::scan_table_in_txn(
            txn,
            &child,
            RowLock::None,
            LockWait::Block,
            &physical,
            None,
        )?;
        for row in rows {
            if !key_matches(&row.values, &child_idx, &key) {
                continue;
            }
            if fk.on_delete_cascade {
                crate::delete::apply_row_delete(txn, &child, &row)?;
                apply_delete_cascades(txn, domain, &child_db, &child, &row.values)?;
            } else {
                let mut updated = row.values.clone();
                for &i in &child_idx {
                    updated[i] = Datum::Null;
                }
                apply_row_update(txn, &child, &row, updated.clone())?;
                apply_update_cascades_pairs(
                    txn,
                    domain,
                    &child_db,
                    &child,
                    &[(&row.values, &updated)],
                    1,
                )?;
            }
        }
    }
    Ok(())
}

pub(crate) fn apply_row_update(
    txn: &mut dyn Transaction,
    info: &TableInfo,
    scanned: &ScannedRow,
    new_values: Vec<Datum>,
) -> Result<()> {
    apply_row_updates(txn, info, &[(scanned.clone(), new_values)])
}

/// Apply several updates of one table atomically: every old row key and index
/// entry is removed before any new row is written, so a statement that shifts
/// primary keys in place (`UPDATE t SET id = id + 1`) cannot overwrite a row
/// that has not been moved yet.
pub(crate) fn apply_row_updates(
    txn: &mut dyn Transaction,
    info: &TableInfo,
    rows: &[(ScannedRow, Vec<Datum>)],
) -> Result<()> {
    let col_ids: Vec<i64> = info.columns.iter().map(|c| c.id).collect();
    let mut planned = Vec::with_capacity(rows.len());
    for (scanned, new_values) in rows {
        // Only an integer clustered PRIMARY KEY changes the row handle; heap
        // tables keep their allocated `_tidb_rowid` across updates.
        let new_handle = if info.pk_is_handle {
            info.indices
                .iter()
                .find(|idx| idx.primary)
                .and_then(|idx| idx.columns.first())
                .and_then(|c| new_values.get(c.offset as usize))
                .and_then(|d| match d {
                    Datum::I64(v) => Some(*v),
                    Datum::Year(v) => Some(*v),
                    Datum::U64(v) => Some(*v as i64),
                    _ => None,
                })
                .unwrap_or(scanned.handle)
        } else {
            scanned.handle
        };
        let new_physical = locate_partition_for_row(info, new_values)?;
        planned.push((scanned, new_values, new_handle, new_physical));
    }
    for (scanned, _, _, _) in &planned {
        delete_index_keys(
            txn,
            info,
            scanned.handle,
            &scanned.values,
            scanned.physical_id,
        )?;
        txn.delete(encode_row_key_with_handle(scanned.physical_id, scanned.handle).as_bytes())?;
    }
    for (_, new_values, new_handle, new_physical) in &planned {
        txn.set(
            encode_row_key_with_handle(*new_physical, *new_handle).as_bytes(),
            &encode_row(&col_ids, new_values),
        )?;
        write_index_keys(txn, info, *new_handle, new_values, *new_physical)?;
    }
    Ok(())
}

/// Bind the UPDATE row's columns inside each assignment's subqueries so the
/// subquery can be evaluated without an Apply (`SET name = (SELECT … WHERE
/// inner.id = outer.fk)`).
#[allow(clippy::too_many_arguments)]
fn bind_outer_assignments(
    list: &[Assignment],
    info: &TableInfo,
    outer_table: &str,
    col_names: &[String],
    values: &[Datum],
    domain: &Arc<Domain>,
    current_db: &str,
    txn: &Arc<TxnHandle>,
    runner: &crate::cte::CteRunner,
) -> Result<Vec<Assignment>> {
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        if !item.expr.has_subquery() {
            out.push(item.clone());
            continue;
        }
        let _ = info;
        let bound = bind_outer_refs(&item.expr, outer_table, col_names, values, &[]);
        let expr = pre_evaluate_dml_predicate(&bound, domain, current_db, txn, runner)?;
        out.push(Assignment {
            table: item.table.clone(),
            column: item.column.clone(),
            expr,
        });
    }
    Ok(out)
}

/// Replace references to the UPDATE target's columns with their current
/// values. Inside a subquery only table-qualified references to the target
/// table are rewritten, so inner columns of the same name stay untouched.
fn bind_outer_refs(
    expr: &sealdb_parser::ast::ExprNode,
    outer_table: &str,
    col_names: &[String],
    values: &[Datum],
    inner_tables: &[String],
) -> sealdb_parser::ast::ExprNode {
    use sealdb_parser::ast::ExprNode;
    use sealdb_parser::ast::expressions::ValueExpr;

    let inside = !inner_tables.is_empty();
    match expr {
        ExprNode::Column(c) => {
            let qualified_outer = c
                .table
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case(outer_table));
            let bare_outer = c.table.is_none() && !inside;
            let shadowed = c
                .table
                .as_deref()
                .is_some_and(|t| inner_tables.iter().any(|i| i.eq_ignore_ascii_case(t)));
            if !shadowed && (qualified_outer || bare_outer) {
                let name = c.name.as_str();
                if let Some(i) = col_names.iter().position(|n| {
                    n.rsplit('.')
                        .next()
                        .is_some_and(|b| b.eq_ignore_ascii_case(name))
                }) {
                    return ExprNode::Value(ValueExpr {
                        datum: values[i].clone(),
                    });
                }
            }
            expr.clone()
        }
        ExprNode::Binary(b) => {
            let mut b = b.clone();
            b.left = Box::new(bind_outer_refs(
                &b.left,
                outer_table,
                col_names,
                values,
                inner_tables,
            ));
            b.right = Box::new(bind_outer_refs(
                &b.right,
                outer_table,
                col_names,
                values,
                inner_tables,
            ));
            ExprNode::Binary(b)
        }
        ExprNode::Unary(u) => {
            let mut u = u.clone();
            u.expr = Box::new(bind_outer_refs(
                &u.expr,
                outer_table,
                col_names,
                values,
                inner_tables,
            ));
            ExprNode::Unary(u)
        }
        ExprNode::Func(f) => {
            let mut f = f.clone();
            f.args = f
                .args
                .iter()
                .map(|a| bind_outer_refs(a, outer_table, col_names, values, inner_tables))
                .collect();
            ExprNode::Func(f)
        }
        ExprNode::Cast(c) => {
            let mut c = c.clone();
            c.expr = Box::new(bind_outer_refs(
                &c.expr,
                outer_table,
                col_names,
                values,
                inner_tables,
            ));
            ExprNode::Cast(c)
        }
        ExprNode::InList(l) => {
            let mut l = l.clone();
            l.expr = Box::new(bind_outer_refs(
                &l.expr,
                outer_table,
                col_names,
                values,
                inner_tables,
            ));
            l.list = l
                .list
                .iter()
                .map(|e| bind_outer_refs(e, outer_table, col_names, values, inner_tables))
                .collect();
            ExprNode::InList(l)
        }
        ExprNode::Between(b) => {
            let mut b = b.clone();
            b.expr = Box::new(bind_outer_refs(
                &b.expr,
                outer_table,
                col_names,
                values,
                inner_tables,
            ));
            b.low = Box::new(bind_outer_refs(
                &b.low,
                outer_table,
                col_names,
                values,
                inner_tables,
            ));
            b.high = Box::new(bind_outer_refs(
                &b.high,
                outer_table,
                col_names,
                values,
                inner_tables,
            ));
            ExprNode::Between(b)
        }
        ExprNode::Like(l) => {
            let mut l = l.clone();
            l.expr = Box::new(bind_outer_refs(
                &l.expr,
                outer_table,
                col_names,
                values,
                inner_tables,
            ));
            l.pattern = Box::new(bind_outer_refs(
                &l.pattern,
                outer_table,
                col_names,
                values,
                inner_tables,
            ));
            ExprNode::Like(l)
        }
        ExprNode::IsNull(i) => {
            let mut i = i.clone();
            i.expr = Box::new(bind_outer_refs(
                &i.expr,
                outer_table,
                col_names,
                values,
                inner_tables,
            ));
            ExprNode::IsNull(i)
        }
        ExprNode::Case(c) => {
            let mut c = c.clone();
            if let Some(operand) = &c.operand {
                c.operand = Some(Box::new(bind_outer_refs(
                    operand,
                    outer_table,
                    col_names,
                    values,
                    inner_tables,
                )));
            }
            c.when_then = c
                .when_then
                .iter()
                .map(|(when, then)| {
                    (
                        bind_outer_refs(when, outer_table, col_names, values, inner_tables),
                        bind_outer_refs(then, outer_table, col_names, values, inner_tables),
                    )
                })
                .collect();
            if let Some(else_expr) = &c.else_expr {
                c.else_expr = Some(Box::new(bind_outer_refs(
                    else_expr,
                    outer_table,
                    col_names,
                    values,
                    inner_tables,
                )));
            }
            ExprNode::Case(c)
        }
        ExprNode::ScalarSubquery(s) => {
            let mut s = s.clone();
            if let sealdb_parser::ast::ResultSetNode::Select(query) = s.query.as_ref() {
                s.query = Box::new(sealdb_parser::ast::ResultSetNode::Select(bind_outer_query(
                    query,
                    outer_table,
                    col_names,
                    values,
                    inner_tables,
                )));
            }
            ExprNode::ScalarSubquery(s)
        }
        _ => expr.clone(),
    }
}

fn bind_outer_query(
    query: &sealdb_parser::ast::SelectStmt,
    outer_table: &str,
    col_names: &[String],
    values: &[Datum],
    outer_inner: &[String],
) -> sealdb_parser::ast::SelectStmt {
    let mut inner: Vec<String> = outer_inner.to_vec();
    inner.extend(
        query
            .join_tables()
            .into_iter()
            .flat_map(|t| [t.name.clone(), t.resolve_name().to_string()]),
    );
    let mut q = query.clone();
    for field in &mut q.fields {
        field.expr = bind_outer_refs(&field.expr, outer_table, col_names, values, &inner);
    }
    if let Some(selection) = &q.selection {
        q.selection = Some(bind_outer_refs(
            selection,
            outer_table,
            col_names,
            values,
            &inner,
        ));
    }
    if let Some(having) = &q.having {
        q.having = Some(bind_outer_refs(
            having,
            outer_table,
            col_names,
            values,
            &inner,
        ));
    }
    q.group_by = q
        .group_by
        .iter()
        .map(|e| bind_outer_refs(e, outer_table, col_names, values, &inner))
        .collect();
    for item in &mut q.order_by {
        item.expr = bind_outer_refs(&item.expr, outer_table, col_names, values, &inner);
    }
    for join in &mut q.joins {
        join.on = bind_outer_refs(&join.on, outer_table, col_names, values, &inner);
    }
    q
}
