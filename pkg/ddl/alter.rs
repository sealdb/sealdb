// /ALTER TABLE ADD/DROP COLUMN|INDEX|PARTITION, CHANGE/MODIFY/RENAME,
// AFTER/FIRST, ALGORITHM/LOCK (accepted, in-place).
// Completeness wave / not this feature: generated columns, nested subpartition storage,
// multi-schema-state jobs.
use crate::create_table::{
    affinity_setting, field_type_from_name_with_binary, is_temporal_type, make_check_constraint,
    next_check_constraint_name, normalize_default, referenced_by_foreign_key,
    references_identifier, requote_default, resolve_qualified_column_name, ttl_column_name,
    validate_column_name, validate_default_fsp, validate_default_literal, validate_display_width,
    validate_generated_auto_increment, validate_generated_column_refs, validate_generated_expr,
};
use crate::index::{add_index, backfill_index, drop_index_keys, remove_index};
use crate::partition::{
    add_partitions, coalesce_partitions, drop_partitions, exchange_partition, remove_partitioning,
    reorganize_partitions, repartition, truncate_partitions,
};
use crate::table::resolve_name;
use sealdb_errno::{
    ERR_ALTER_OPERATION_NOT_SUPPORTED_REASON, ERR_BAD_DB, ERR_BAD_FIELD, ERR_BLOB_USED_AS_KEY,
    ERR_CANT_DROP_FIELD_OR_KEY, ERR_CANT_REMOVE_ALL_FIELDS, ERR_CHECK_CONSTRAINT_VIOLATED,
    ERR_COLUMN_HAS_EXPRESSION_INDEX_DEPENDENT, ERR_COLUMN_REFERENCED_BY_PARTIAL_INDEX,
    ERR_COLUMN_WITH_GENERATED_DEPENDENCIES, ERR_CONSTRAINT_DOES_NOT_EXIST,
    ERR_DEPENDENT_BY_FOREIGN_KEY, ERR_DEPENDENT_BY_GENERATED_COLUMN,
    ERR_DEPENDENT_BY_PARTITION_FUNCTIONAL, ERR_DEPENDENT_BY_REFERENCED_TABLE,
    ERR_DROP_COLUMN_WITH_CHECK_CONSTRAINT, ERR_DROP_INDEX_NEEDED_IN_FK, ERR_DUP_FIELDNAME,
    ERR_DUP_KEYNAME, ERR_FK_COLUMN_CANNOT_CHANGE, ERR_FK_COLUMN_CANNOT_CHANGE_CHILD,
    ERR_FK_INCOMPATIBLE_COLUMNS, ERR_FORBID_SCHEMA_CHANGE, ERR_INVALID_AUTO_RANDOM,
    ERR_KEY_DOES_NOT_EXIST, ERR_NO_SUCH_TABLE, ERR_OPT_ON_TEMPORARY_TABLE, ERR_PARSE_ERROR,
    ERR_PK_INDEX_CANT_BE_INVISIBLE, ERR_PRIMARY_CANT_HAVE_NULL, ERR_TABLE_EXISTS,
    ERR_TABLE_MUST_HAVE_COLUMNS, ERR_TOO_LONG_FIELD_COMMENT, ERR_TOO_LONG_TABLE_COMMENT,
    ERR_TOO_MANY_FIELDS, ERR_TTL_DROP_COLUMN, ERR_TTL_FK_REFERENCED, ERR_TTL_INVALID_COLUMN,
    ERR_TTL_NO_CONFIG, ERR_UNKNOWN_ERROR, ERR_UNKNOWN_PARTITION, ERR_UNSUPPORTED_DDL_OPERATION,
    ERR_UNSUPPORTED_MODIFY_CHARSET, ERR_UNSUPPORTED_ON_CACHE_TABLE,
    ERR_UNSUPPORTED_ON_GENERATED_COLUMN, ERR_UNSUPPORTED_USING_SEQUENCE_AS_DEFAULT_VALUE,
    ERR_WARN_TABLE_TYPE_NOT_SUPPORT_FULLTEXT, ERR_WRONG_OBJECT, Error, Result,
};
use sealdb_infoschema::InfoSchema;
use sealdb_kv::Storage;
use sealdb_meta::{ColumnInfo, Mutator, TableInfo};

/// Reserved schema holding a session's temporary tables.
use sealdb_parser::ast::{
    AlterTableSpec, AlterTableStmt, CheckDef, ColumnPosition, GeneratedColumn, IndexPart, TableName,
};
use sealdb_parser::model::CIStr;
use sealdb_tablecodec::{decode_row, encode_row, gen_table_record_prefix, next_prefix};
use sealdb_types::field_type::{TYPE_ENUM, TYPE_LONG_LONG, TYPE_SET};
use sealdb_types::{EvalType, FieldType};

/// TiDB `ResolveAlterTableSpec` algorithm resolution. Returns the warning list
/// for choices that TiDB silently upgrades to a better supported algorithm, or
/// an error (1846) when the requested algorithm cannot be satisfied at all.
///
/// SealDB implements the same supported-algorithm matrix as TiDB: `ADD INDEX`
/// / `ADD FOREIGN KEY` / `ADD CHECK` use `INPLACE`; every other operation uses
/// `INSTANT`. `LOCK` is accepted and ignored (as in TiDB), and the last
/// `ALGORITHM` spec in the statement wins.
pub fn resolve_alter_algorithm_warnings(stmt: &AlterTableStmt) -> Result<Vec<(i32, String)>> {
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    enum Algo {
        Copy,
        Inplace,
        Instant,
    }
    fn label(a: Algo) -> &'static str {
        match a {
            Algo::Copy => "COPY",
            Algo::Inplace => "INPLACE",
            Algo::Instant => "INSTANT",
        }
    }
    fn parse(text: &str) -> Result<Option<Algo>> {
        if text.eq_ignore_ascii_case("DEFAULT") {
            Ok(None)
        } else if text.eq_ignore_ascii_case("COPY") {
            Ok(Some(Algo::Copy))
        } else if text.eq_ignore_ascii_case("INPLACE") {
            Ok(Some(Algo::Inplace))
        } else if text.eq_ignore_ascii_case("INSTANT") {
            Ok(Some(Algo::Instant))
        } else {
            Err(Error::new(
                ERR_ALTER_OPERATION_NOT_SUPPORTED_REASON,
                format!("Unknown ALGORITHM '{text}'"),
            ))
        }
    }

    let mut requested: Option<Algo> = None;
    for spec in &stmt.specs {
        if let AlterTableSpec::Algorithm(name) = spec {
            requested = parse(name)?;
        }
    }
    let mut warnings = Vec::new();
    for spec in &stmt.specs {
        let support = match spec {
            // TiDB `isIgnorableSpec`.
            AlterTableSpec::Algorithm(_) | AlterTableSpec::Lock(_) => continue,
            // TiDB `AlterTableAddConstraint`.
            AlterTableSpec::AddIndex(_)
            | AlterTableSpec::AddForeignKey(_)
            | AlterTableSpec::AddCheck { .. } => Algo::Inplace,
            _ => Algo::Instant,
        };
        let Some(specify) = requested else {
            continue;
        };
        if specify <= support {
            if specify != support {
                warnings.push((
                    ERR_ALTER_OPERATION_NOT_SUPPORTED_REASON,
                    format!(
                        "ALGORITHM={} is not supported. Reason: Cannot alter table by {}. Try ALGORITHM={}.",
                        label(specify),
                        label(specify),
                        label(support)
                    ),
                ));
            }
        } else {
            return Err(Error::new(
                ERR_ALTER_OPERATION_NOT_SUPPORTED_REASON,
                format!(
                    "ALGORITHM={} is not supported. Reason: Cannot alter table by {}. Try ALGORITHM={}.",
                    label(specify),
                    label(specify),
                    label(support)
                ),
            ));
        }
    }
    Ok(warnings)
}

pub fn alter_table(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &AlterTableStmt,
    current_db: &str,
    storage: &dyn Storage,
) -> Result<()> {
    // TiDB `AlterTable` runs `ResolveAlterTableSpec` before resolving the
    // target table: an unsupported `ALGORITHM` reports 1846 even when the
    // table does not exist.
    let _ = resolve_alter_algorithm_warnings(stmt)?;
    // TiDB `AlterTable` resolves the target table before looking at the
    // individual specs, so even an ignored option (`ALTER TABLE missing
    // COMMENT '…'`) reports 1146 / 1049.
    let (schema, table) = resolve_name(&stmt.table, current_db)?;
    if is.schema_by_name(&schema).is_none() {
        return Err(Error::new(
            ERR_BAD_DB,
            format!("Unknown database '{schema}'"),
        ));
    }
    if is.table_by_name(&schema, &table).is_none() {
        return Err(Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        ));
    }
    let target = is
        .table_by_name(&schema, &table)
        .expect("table existence checked above");
    // TiDB `DDLExec.executeAlterTable`: a local temporary table rejects every
    // ALTER TABLE (8200) before the individual specs are examined. Global
    // temporary tables go through the normal path (options unsupported on
    // temporary tables are refused individually).
    if target.temporary && !target.on_commit_delete_rows {
        let ddl = if stmt.from_rename_table {
            "RENAME TABLE"
        } else {
            "ALTER TABLE"
        };
        return Err(Error::new(
            ERR_UNSUPPORTED_DDL_OPERATION,
            format!("TiDB doesn't support {ddl} for local temporary table"),
        ));
    }
    // `RENAME TABLE a TO b, c TO d` — one DDL job renames every pair at once;
    // the pairs are resolved against the pre-statement schema so swaps work.
    if stmt.from_rename_table
        && let [AlterTableSpec::RenameTables(pairs)] = stmt.specs.as_slice()
    {
        return rename_table_pairs(meta, is, pairs, current_db);
    }
    // TiDB `checkMultiSchemaInfo` (multi-spec ALTER): the same column may not
    // be added, dropped, changed or modified twice (8200), and the statement
    // may not remove every visible column (1090 / 1113).
    if stmt.specs.len() > 1 {
        let current = is
            .table_by_name(&schema, &table)
            .expect("table existence checked above");
        // TiDB only supports `AUTO_ID_CACHE` as the sole spec of a statement
        // (`Unsupported multi schema change for modify auto id cache`). The
        // injected `ALGORITHM`/`LOCK` marker is not a user spec.
        if stmt
            .specs
            .iter()
            .filter(|spec| !matches!(spec, AlterTableSpec::Algorithm(_) | AlterTableSpec::Lock(_)))
            .count()
            > 1
            && stmt.specs.iter().any(|spec| {
                matches!(spec, AlterTableSpec::TableOption { name, .. }
                    if name.eq_ignore_ascii_case("AUTO_ID_CACHE"))
            })
        {
            return Err(Error::new(
                ERR_UNSUPPORTED_DDL_OPERATION,
                "Unsupported multi schema change for modify auto id cache",
            ));
        }
        let mut touched: Vec<String> = Vec::new();
        let mut add_cnt = 0usize;
        let mut drop_names: Vec<String> = Vec::new();
        // Columns the statement renames/modifies or drops: an index or a
        // generated column added by it may not refer to them (8200).
        let mut changed_cols: Vec<String> = Vec::new();
        for spec in &stmt.specs {
            match spec {
                AlterTableSpec::AddColumn {
                    if_not_exists,
                    column,
                    ..
                } => {
                    // TiDB preprocess `checkAddColumn`: a column that already
                    // exists is 1060, before the multi-schema checks run;
                    // `IF NOT EXISTS` downgrades it to a note and skips the
                    // definition.
                    if current
                        .columns
                        .iter()
                        .any(|c| c.name.o().eq_ignore_ascii_case(&column.name))
                    {
                        if *if_not_exists {
                            sealdb_expression::note_message(
                                ERR_DUP_FIELDNAME,
                                format!("Duplicate column name '{}'", column.name),
                            );
                            continue;
                        }
                        return Err(Error::new(
                            ERR_DUP_FIELDNAME,
                            format!("Duplicate column name '{}'", column.name),
                        ));
                    }
                    add_cnt += 1;
                    let name = column.name.to_lowercase();
                    if touched.contains(&name) {
                        return Err(Error::new(
                            ERR_UNSUPPORTED_DDL_OPERATION,
                            format!("Unsupported operate same column '{name}'"),
                        ));
                    }
                    touched.push(name);
                }
                AlterTableSpec::DropColumn { name, .. } => {
                    let lower = name.to_lowercase();
                    if touched.contains(&lower) {
                        return Err(Error::new(
                            ERR_UNSUPPORTED_DDL_OPERATION,
                            format!("Unsupported operate same column '{lower}'"),
                        ));
                    }
                    touched.push(lower.clone());
                    changed_cols.push(lower);
                    // `DROP COLUMN IF EXISTS` of a missing column drops nothing
                    // (1091 note), so it does not count towards 1090.
                    if current
                        .columns
                        .iter()
                        .any(|c| c.name.o().eq_ignore_ascii_case(name))
                    {
                        drop_names.push(name.clone());
                    }
                }
                AlterTableSpec::ModifyColumn { name, .. } => {
                    let lower = name.to_lowercase();
                    if touched.contains(&lower) {
                        return Err(Error::new(
                            ERR_UNSUPPORTED_DDL_OPERATION,
                            format!("Unsupported operate same column '{lower}'"),
                        ));
                    }
                    touched.push(lower.clone());
                    changed_cols.push(lower);
                }
                AlterTableSpec::ChangeColumn { old_name, .. } => {
                    let lower = old_name.to_lowercase();
                    if touched.contains(&lower) {
                        return Err(Error::new(
                            ERR_UNSUPPORTED_DDL_OPERATION,
                            format!("Unsupported operate same column '{lower}'"),
                        ));
                    }
                    touched.push(lower.clone());
                    changed_cols.push(lower);
                }
                _ => {}
            }
        }
        // TiDB `checkMultiSchemaInfo` continued: one index may not be added (or
        // dropped) twice, an index added by the statement may not cover a
        // column it also modifies or drops, a generated column it adds may not
        // read such a column, and an `AFTER <col>` position may not name a
        // dropped column (8200).
        let expr_columns = |text: &str| -> Vec<String> {
            sealdb_parser::sqlparser_bridge::lower::parse_expr(text)
                .map(|expr| {
                    expr.referenced_columns()
                        .into_iter()
                        .map(|(_table, name)| name.to_lowercase())
                        .collect()
                })
                .unwrap_or_default()
        };
        let same_column = |col: &str| {
            Error::new(
                ERR_UNSUPPORTED_DDL_OPERATION,
                format!("Unsupported operate same column '{col}'"),
            )
        };
        let same_index = |name: &str| {
            Error::new(
                ERR_UNSUPPORTED_DDL_OPERATION,
                format!("Unsupported operate same index '{name}'"),
            )
        };
        let mut added_indexes: Vec<String> = Vec::new();
        let mut dropped_indexes: Vec<String> = Vec::new();
        for spec in &stmt.specs {
            let position = match spec {
                AlterTableSpec::AddColumn { position, .. }
                | AlterTableSpec::ChangeColumn { position, .. }
                | AlterTableSpec::ModifyColumn { position, .. } => position,
                _ => &ColumnPosition::None,
            };
            if let ColumnPosition::After(after) = position
                && drop_names
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(after))
            {
                return Err(same_column(&after.to_lowercase()));
            }
            match spec {
                AlterTableSpec::AddIndex(def) => {
                    if !def.primary && !def.name.is_empty() {
                        let key = def.name.to_lowercase();
                        if added_indexes.contains(&key) {
                            return Err(same_index(&def.name));
                        }
                        added_indexes.push(key);
                    }
                    let mut refs: Vec<String> = Vec::new();
                    for part in &def.columns {
                        match part {
                            IndexPart::Column(name) | IndexPart::Prefix { name, .. } => {
                                refs.push(name.to_lowercase());
                            }
                            IndexPart::Expression(text) => refs.extend(expr_columns(text)),
                        }
                    }
                    if let Some(col) = refs.into_iter().find(|col| changed_cols.contains(col)) {
                        return Err(same_column(&col));
                    }
                }
                AlterTableSpec::DropIndex { name, .. } => {
                    let key = name.to_lowercase();
                    if dropped_indexes.contains(&key) {
                        return Err(same_index(name));
                    }
                    dropped_indexes.push(key);
                }
                AlterTableSpec::AddColumn { column, .. } => {
                    if let Some(generated) = &column.generated
                        && let Some(col) = expr_columns(&generated.expr)
                            .into_iter()
                            .find(|col| changed_cols.contains(col))
                    {
                        return Err(same_column(&col));
                    }
                }
                _ => {}
            }
        }
        // TiDB resolves a spec's `FIRST`/`AFTER <col>` position against the
        // table as it was before the statement: a multi-spec ALTER cannot
        // position a column relative to one it adds (or moves) itself (1054).
        for spec in &stmt.specs {
            let (target, position) = match spec {
                AlterTableSpec::AddColumn {
                    column, position, ..
                } => (Some(column.name.as_str()), position),
                AlterTableSpec::ChangeColumn {
                    new_name, position, ..
                } => (Some(new_name.as_str()), position),
                AlterTableSpec::ModifyColumn { name, position, .. } => {
                    (Some(name.as_str()), position)
                }
                _ => (None, &ColumnPosition::None),
            };
            let ColumnPosition::After(after) = position else {
                continue;
            };
            let Some(after_col) = current
                .columns
                .iter()
                .find(|c| c.name.o().eq_ignore_ascii_case(after))
            else {
                return Err(Error::new(
                    ERR_BAD_FIELD,
                    format!("Unknown column '{after}' in '{table}'"),
                ));
            };
            if target.is_some_and(|name| name.eq_ignore_ascii_case(after_col.name.o())) {
                return Err(Error::new(
                    ERR_BAD_FIELD,
                    format!("Unknown column '{after}' in '{table}'"),
                ));
            }
        }
        if !drop_names.is_empty() {
            let info = current;
            let visible = info.columns.iter().filter(|c| !c.hidden).count();
            if visible + add_cnt <= drop_names.len() {
                return Err(if info.columns.len() > visible {
                    Error::new(
                        ERR_TABLE_MUST_HAVE_COLUMNS,
                        "A table must have at least 1 column",
                    )
                } else {
                    Error::new(
                        ERR_CANT_REMOVE_ALL_FIELDS,
                        "You can't delete all columns with ALTER TABLE; use DROP TABLE instead",
                    )
                });
            }
        }
        // TiDB `checkOperateDropIndexUseByForeignKey`: an index dropped by this
        // statement cannot also be the only one backing a foreign key added in
        // the same statement (1553).
        let dropping: Vec<&str> = stmt
            .specs
            .iter()
            .filter_map(|spec| match spec {
                AlterTableSpec::DropIndex { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        if !dropping.is_empty() {
            for spec in &stmt.specs {
                let AlterTableSpec::AddForeignKey(fk) = spec else {
                    continue;
                };
                let dropped = current.indices.iter().find(|index| {
                    dropping
                        .iter()
                        .any(|name| index.name.o().eq_ignore_ascii_case(name))
                        && index_covers_columns(index, &fk.columns)
                });
                let Some(dropped) = dropped else {
                    continue;
                };
                let remaining = current.indices.iter().any(|index| {
                    !dropping
                        .iter()
                        .any(|name| index.name.o().eq_ignore_ascii_case(name))
                        && index_covers_columns(index, &fk.columns)
                });
                if !remaining {
                    return Err(Error::new(
                        ERR_DROP_INDEX_NEEDED_IN_FK,
                        format!(
                            "Cannot drop index '{}': needed in a foreign key constraint",
                            dropped.name.o()
                        ),
                    ));
                }
            }
        }
        // TiDB resolves `ADD INDEX` / `DROP INDEX` names against the schema as
        // it was before the statement: an index dropped by the same ALTER still
        // blocks adding an index of that name (1061), and an index added by it
        // is not visible to a later `DROP INDEX` (1091).
        for spec in &stmt.specs {
            match spec {
                AlterTableSpec::AddIndex(def) if !def.primary && !def.anonymous => {
                    let dropped_here = stmt.specs.iter().any(|other| {
                        matches!(other, AlterTableSpec::DropIndex { name, .. }
                            if name.eq_ignore_ascii_case(&def.name))
                    });
                    if dropped_here
                        && current
                            .indices
                            .iter()
                            .any(|idx| idx.name.o().eq_ignore_ascii_case(&def.name))
                    {
                        return Err(Error::new(
                            ERR_DUP_KEYNAME,
                            format!("Duplicate key name '{}'", def.name),
                        ));
                    }
                }
                AlterTableSpec::DropIndex { name, .. } => {
                    let added_here = stmt.specs.iter().any(|other| {
                        matches!(other, AlterTableSpec::AddIndex(def)
                            if !def.primary && !def.anonymous
                                && def.name.eq_ignore_ascii_case(name))
                    });
                    if added_here
                        && !current
                            .indices
                            .iter()
                            .any(|idx| idx.name.o().eq_ignore_ascii_case(name))
                    {
                        return Err(Error::new(
                            ERR_CANT_DROP_FIELD_OR_KEY,
                            format!("index {name} doesn't exist"),
                        ));
                    }
                }
                _ => {}
            }
        }
    }
    let mut snapshot = is.clone();
    for spec in &stmt.specs {
        // TiDB refuses every other ALTER TABLE on a cached table
        // (`ALTER TABLE … NOCACHE` itself is the way out). `RENAME TABLE` is
        // the one spec TiDB reports under its own statement name.
        if !matches!(
            spec,
            AlterTableSpec::Cache { .. }
                | AlterTableSpec::Algorithm(_)
                | AlterTableSpec::Lock(_)
                | AlterTableSpec::TableOption { .. }
        ) && let Ok((schema, table)) = resolve_name(&stmt.table, current_db)
            && snapshot
                .table_by_name(&schema, &table)
                .is_some_and(|info| info.cached_table)
        {
            let kind = if matches!(
                spec,
                AlterTableSpec::RenameTable { .. } | AlterTableSpec::RenameTables(_)
            ) {
                "Rename Table"
            } else {
                "Alter Table"
            };
            return Err(Error::new(
                ERR_UNSUPPORTED_ON_CACHE_TABLE,
                format!("'{kind}' is unsupported on cache tables."),
            ));
        }
        match spec {
            AlterTableSpec::AddColumn {
                if_not_exists,
                column,
                position,
            } => add_column(
                meta,
                &snapshot,
                stmt,
                column,
                position,
                *if_not_exists,
                current_db,
                storage,
            )?,
            AlterTableSpec::AlterColumnDefault { name, default } => {
                alter_column_default(meta, &snapshot, stmt, name, default.as_ref(), current_db)?
            }
            AlterTableSpec::DropColumn { if_exists, name } => {
                drop_column(
                    meta,
                    &snapshot,
                    stmt,
                    name,
                    *if_exists,
                    current_db,
                    stmt.specs.len() > 1,
                    storage,
                )?;
            }
            AlterTableSpec::AddIndex(index) => {
                // TiDB's InnoDB cannot store a FULLTEXT index: warn 1214 and
                // leave the table unchanged.
                if index.fulltext {
                    sealdb_expression::note_warning(
                        ERR_WARN_TABLE_TYPE_NOT_SUPPORT_FULLTEXT,
                        "The used table type doesn't support FULLTEXT indexes",
                    );
                    continue;
                }
                add_index(
                    meta,
                    &snapshot,
                    &stmt.table,
                    index,
                    false,
                    current_db,
                    storage,
                )?;
            }
            AlterTableSpec::DropIndex { if_exists, name } => {
                remove_index(
                    meta,
                    &snapshot,
                    &stmt.table,
                    name,
                    *if_exists,
                    current_db,
                    storage,
                )?;
            }
            AlterTableSpec::ChangeColumn {
                old_name,
                new_name,
                type_name,
                binary_literal_members,
                default,
                generated,
                auto_random,
                auto_random_range,
                not_null,
                charset,
                collate,
                comment,
                zerofill,
                binary_attr,
                position,
            } => {
                let (schema, table) = resolve_name(&stmt.table, current_db)?;
                let old_name = resolve_qualified_column_name(old_name, &schema, &table)?;
                let new_name = resolve_qualified_column_name(new_name, &schema, &table)?;
                change_column(
                    meta,
                    &snapshot,
                    stmt,
                    &old_name,
                    &new_name,
                    Some(type_name),
                    binary_literal_members,
                    default.as_ref(),
                    generated.as_ref(),
                    *auto_random,
                    *auto_random_range,
                    *not_null,
                    charset.as_deref(),
                    collate.as_deref(),
                    comment.as_deref(),
                    *zerofill,
                    *binary_attr,
                    position,
                    current_db,
                    storage,
                )?
            }
            AlterTableSpec::ModifyColumn {
                name,
                type_name,
                binary_literal_members,
                default,
                generated,
                auto_random,
                auto_random_range,
                not_null,
                charset,
                collate,
                comment,
                zerofill,
                binary_attr,
                position,
            } => {
                let (schema, table) = resolve_name(&stmt.table, current_db)?;
                let name = resolve_qualified_column_name(name, &schema, &table)?;
                change_column(
                    meta,
                    &snapshot,
                    stmt,
                    &name,
                    &name,
                    Some(type_name),
                    binary_literal_members,
                    default.as_ref(),
                    generated.as_ref(),
                    *auto_random,
                    *auto_random_range,
                    *not_null,
                    charset.as_deref(),
                    collate.as_deref(),
                    comment.as_deref(),
                    *zerofill,
                    *binary_attr,
                    position,
                    current_db,
                    storage,
                )?
            }
            AlterTableSpec::RenameColumn { old_name, new_name } => change_column(
                meta,
                &snapshot,
                stmt,
                old_name,
                new_name,
                None,
                &[],
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                false,
                false,
                &ColumnPosition::None,
                current_db,
                storage,
            )?,
            AlterTableSpec::RenameTable { new_name } => {
                rename_table(meta, &snapshot, stmt, new_name, current_db)?;
            }
            AlterTableSpec::RenameTables(_) => {
                return Err(Error::unsupported("RENAME TABLE inside ALTER TABLE"));
            }
            AlterTableSpec::AutoRandomBase(base) => {
                let (schema, table) = resolve_name(&stmt.table, current_db)?;
                let db = snapshot.schema_by_name(&schema).ok_or_else(|| {
                    Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'"))
                })?;
                let mut info = snapshot
                    .table_by_name(&schema, &table)
                    .cloned()
                    .ok_or_else(|| {
                        Error::new(
                            ERR_NO_SUCH_TABLE,
                            format!("Table '{schema}.{table}' doesn't exist"),
                        )
                    })?;
                info.auto_random_base = Some(*base);
                meta.update_table(db.id, &info)?;
                meta.gen_schema_version()?;
            }
            AlterTableSpec::PartitionPlacementPolicy { partition, policy } => {
                let (schema, table) = resolve_name(&stmt.table, current_db)?;
                let db = snapshot.schema_by_name(&schema).ok_or_else(|| {
                    Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'"))
                })?;
                let mut info = snapshot
                    .table_by_name(&schema, &table)
                    .cloned()
                    .ok_or_else(|| {
                        Error::new(
                            ERR_NO_SUCH_TABLE,
                            format!("Table '{schema}.{table}' doesn't exist"),
                        )
                    })?;
                let Some(partitions) = info.partition.as_mut() else {
                    return Err(Error::new(
                        ERR_UNSUPPORTED_DDL_OPERATION,
                        "Unsupported partition placement policy on a non-partitioned table",
                    ));
                };
                let Some(def) = partitions
                    .definitions
                    .iter_mut()
                    .find(|def| def.name.o().eq_ignore_ascii_case(partition))
                else {
                    return Err(Error::new(
                        ERR_UNKNOWN_PARTITION,
                        format!("Unknown partition '{partition}' in table '{table}'"),
                    ));
                };
                def.placement_policy = policy.clone();
                meta.update_table(db.id, &info)?;
                meta.gen_schema_version()?;
            }
            AlterTableSpec::RenameIndex { old_name, new_name } => {
                rename_index(meta, &snapshot, stmt, old_name, new_name, current_db)?
            }
            AlterTableSpec::AlterIndexVisibility { name, invisible } => {
                alter_index_visibility(meta, &snapshot, stmt, name, *invisible, current_db)?
            }
            AlterTableSpec::HypoTiFlashReplica(count) => {
                let (schema, table) = resolve_name(&stmt.table, current_db)?;
                let db = snapshot.schema_by_name(&schema).ok_or_else(|| {
                    Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'"))
                })?;
                let mut info = snapshot
                    .table_by_name(&schema, &table)
                    .cloned()
                    .ok_or_else(|| {
                        Error::new(
                            ERR_NO_SUCH_TABLE,
                            format!("Table '{schema}.{table}' doesn't exist"),
                        )
                    })?;
                info.hypo_tiflash_replica = *count;
                meta.update_table(db.id, &info)?;
                meta.gen_schema_version()?;
            }
            // ALGORITHM/LOCK and storage table options are accepted and
            // ignored; SealDB DDL is in-place and engine-independent.
            AlterTableSpec::Algorithm(_) | AlterTableSpec::Lock(_) => {}
            // TiDB `validateCommentLength` for `ALTER TABLE … COMMENT = …`
            // (1628); the text is then stored as `TableInfo.Comment`.
            AlterTableSpec::TableComment(comment) => {
                let (schema, table) = resolve_name(&stmt.table, current_db)?;
                crate::create_table::validate_comment_length(
                    ERR_TOO_LONG_TABLE_COMMENT,
                    "table",
                    &table.to_lowercase(),
                    Some(comment),
                    2048,
                )?;
                let db = snapshot.schema_by_name(&schema).ok_or_else(|| {
                    Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'"))
                })?;
                let mut info = snapshot
                    .table_by_name(&schema, &table)
                    .cloned()
                    .ok_or_else(|| {
                        Error::new(
                            ERR_NO_SUCH_TABLE,
                            format!("Table '{schema}.{table}' doesn't exist"),
                        )
                    })?;
                info.comment = comment.clone();
                meta.update_table(db.id, &info)?;
                meta.gen_schema_version()?;
            }
            AlterTableSpec::TableOption { name, value } => {
                let (schema, table) = resolve_name(&stmt.table, current_db)?;
                let db = snapshot.schema_by_name(&schema).ok_or_else(|| {
                    Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'"))
                })?;
                let mut info = snapshot
                    .table_by_name(&schema, &table)
                    .cloned()
                    .ok_or_else(|| {
                        Error::new(
                            ERR_NO_SUCH_TABLE,
                            format!("Table '{schema}.{table}' doesn't exist"),
                        )
                    })?;
                let raw = value.trim_matches(|c| c == '\'' || c == '"').trim();
                if name.eq_ignore_ascii_case("PLACEMENT_POLICY") {
                    if info.temporary {
                        // TiDB `AlterTablePlacement`: placement is rejected on
                        // every temporary table (8006).
                        return Err(Error::new(
                            ERR_OPT_ON_TEMPORARY_TABLE,
                            "`placement` is unsupported on temporary tables.",
                        ));
                    }
                    if value.eq_ignore_ascii_case("default") {
                        info.placement_policy = None;
                    } else {
                        info.placement_policy = Some(raw.to_string());
                    }
                } else if name.eq_ignore_ascii_case("AUTO_ID_CACHE") {
                    let cache = crate::create_table::parse_auto_id_cache(value)?;
                    // TiDB `alterAutoIDCache`: the `AUTO_ID_CACHE=1` allocator is
                    // a different implementation from the batching one, so a
                    // table cannot switch between the two (`SET @@…` is fine).
                    let old = info.auto_id_cache.unwrap_or(30_000);
                    if (old == 1) != (cache == 1) {
                        return Err(Error::new(
                            ERR_UNKNOWN_ERROR,
                            "Can't Alter AUTO_ID_CACHE between 1 and non-1, the underlying implementation is different",
                        ));
                    }
                    info.auto_id_cache = Some(cache);
                } else if name.eq_ignore_ascii_case("AUTO_INCREMENT") {
                    // TiDB `ALTER TABLE … AUTO_INCREMENT = n`: without FORCE the
                    // counter can only move forward; a lower value is kept as-is
                    // with a note 1105 (`using <next> instead`).
                    let target: i64 = raw.parse().map_err(|_| {
                        Error::new(
                            ERR_PARSE_ERROR,
                            format!("Invalid table option auto_increment '{raw}'"),
                        )
                    })?;
                    let next = meta.peek_auto_id(info.id) + 1;
                    if i128::from(target) < next {
                        sealdb_expression::note_message(
                            ERR_UNKNOWN_ERROR,
                            format!(
                                "Can't reset AUTO_INCREMENT to {target} without FORCE option, \
                                 using {next} instead"
                            ),
                        );
                        return Ok(());
                    }
                    meta.set_auto_id(info.id, i128::from(target).saturating_sub(1))?;
                    info.auto_increment = Some(target);
                } else if name.eq_ignore_ascii_case("COMMENT") {
                    crate::create_table::validate_comment_length(
                        ERR_TOO_LONG_TABLE_COMMENT,
                        "table",
                        &table.to_lowercase(),
                        Some(raw),
                        2048,
                    )?;
                    info.comment = raw.to_string();
                } else if name.eq_ignore_ascii_case("CHARSET")
                    || name.eq_ignore_ascii_case("CHARACTER")
                {
                    // `ALTER TABLE … DEFAULT CHARSET = x`: changes the table
                    // default only (existing columns keep their charset).
                    let charset = raw
                        .split_whitespace()
                        .next()
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    if !charset.is_empty() {
                        let collation =
                            sealdb_parser::charset::Collation::default_for_charset(&charset);
                        info.charset = collation.charset;
                        info.collate = collation.name;
                    }
                } else if name.eq_ignore_ascii_case("COLLATE") {
                    let collation = sealdb_parser::charset::Collation::parse(raw);
                    info.charset = collation.charset;
                    info.collate = collation.name;
                } else {
                    // ENGINE / ROW_FORMAT / SHARD_ROW_ID_BITS / …: accepted and
                    // ignored (SealDB DDL is engine-independent).
                    return Ok(());
                }
                meta.update_table(db.id, &info)?;
                meta.gen_schema_version()?;
            }
            AlterTableSpec::Cache { cached } => {
                alter_cache(meta, &snapshot, stmt, *cached, current_db)?
            }
            AlterTableSpec::ConvertCharset { charset, collate } => convert_charset(
                meta,
                &snapshot,
                stmt,
                charset,
                collate.as_deref(),
                current_db,
            )?,
            AlterTableSpec::AddPartition { defs, count } => {
                check_affinity_partition_op(
                    &snapshot,
                    &stmt.table,
                    current_db,
                    "Unsupported ADD PARTITION of a table with AFFINITY option",
                )?;
                add_partitions(
                    meta,
                    &snapshot,
                    &stmt.table,
                    defs,
                    *count,
                    current_db,
                    storage,
                )?;
            }
            AlterTableSpec::Repartition {
                option,
                update_indexes,
            } => {
                check_affinity_partition_op(
                    &snapshot,
                    &stmt.table,
                    current_db,
                    "Unsupported ALTER TABLE PARTITIONING of a table with AFFINITY option",
                )?;
                repartition(
                    meta,
                    &snapshot,
                    &stmt.table,
                    option,
                    update_indexes,
                    current_db,
                    storage,
                )?;
                sealdb_expression::note_warning(
                    sealdb_errno::ERR_UNKNOWN_ERROR,
                    "The statistics of new partitions will be outdated after reorganizing partitions. Please use 'ANALYZE TABLE' statement if you want to update it now".to_string(),
                );
            }
            AlterTableSpec::ExchangePartition {
                partition,
                table: with_table,
            } => {
                check_affinity_partition_op(
                    &snapshot,
                    &stmt.table,
                    current_db,
                    "Unsupported EXCHANGE PARTITION of a table with AFFINITY option",
                )?;
                check_affinity_partition_op(
                    &snapshot,
                    with_table,
                    current_db,
                    "Unsupported EXCHANGE PARTITION of a table with AFFINITY option",
                )?;
                exchange_partition(
                    meta,
                    &snapshot,
                    &stmt.table,
                    partition,
                    with_table,
                    current_db,
                    storage,
                )?;
                // TiDB always asks for fresh statistics after a successful
                // EXCHANGE PARTITION (`SHOW WARNINGS` right after shows 1105).
                sealdb_expression::note_warning(
                    1105,
                    "after the exchange, please analyze related table of the exchange to update statistics",
                );
            }
            AlterTableSpec::DropPartition { if_exists, names } => {
                check_affinity_partition_op(
                    &snapshot,
                    &stmt.table,
                    current_db,
                    "Unsupported DROP PARTITION of a table with AFFINITY option",
                )?;
                drop_partitions(
                    meta,
                    &snapshot,
                    &stmt.table,
                    names,
                    *if_exists,
                    current_db,
                    storage,
                )?;
            }
            AlterTableSpec::TruncatePartition { names } => {
                truncate_partitions(&snapshot, &stmt.table, names, current_db, storage)?;
            }
            AlterTableSpec::SetTtl {
                expr,
                enable,
                job_interval,
            } => alter_ttl(
                meta,
                &snapshot,
                stmt,
                expr.as_deref(),
                *enable,
                job_interval.as_deref(),
                current_db,
            )?,
            AlterTableSpec::RemoveTtl => {
                let (schema, table) = resolve_name(&stmt.table, current_db)?;
                let db = snapshot.schema_by_name(&schema).ok_or_else(|| {
                    Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'"))
                })?;
                let Some(mut info) = snapshot.table_by_name(&schema, &table).cloned() else {
                    return Err(Error::new(
                        ERR_NO_SUCH_TABLE,
                        format!("Table '{schema}.{table}' doesn't exist"),
                    ));
                };
                info.ttl = None;
                meta.update_table(db.id, &info)?;
                meta.gen_schema_version()?;
            }
            AlterTableSpec::SetAffinity(value) => {
                alter_affinity(meta, &snapshot, stmt, value, current_db)?
            }
            AlterTableSpec::RemovePartitioning => {
                check_affinity_partition_op(
                    &snapshot,
                    &stmt.table,
                    current_db,
                    "Unsupported REMOVE PARTITIONING of a table with AFFINITY option",
                )?;
                remove_partitioning(meta, &snapshot, &stmt.table, current_db, storage)?;
            }
            AlterTableSpec::CoalescePartition(num) => {
                check_affinity_partition_op(
                    &snapshot,
                    &stmt.table,
                    current_db,
                    "Unsupported COALESCE PARTITION of a table with AFFINITY option",
                )?;
                coalesce_partitions(meta, &snapshot, &stmt.table, *num, current_db, storage)?;
            }
            AlterTableSpec::UnsupportedPartitionOp(msg) => {
                return Err(Error::new(
                    ERR_UNSUPPORTED_DDL_OPERATION,
                    format!("Unsupported {msg}"),
                ));
            }
            AlterTableSpec::Validation { with } => {
                return Err(Error::new(
                    ERR_UNSUPPORTED_DDL_OPERATION,
                    if *with {
                        "ALTER TABLE WITH VALIDATION is currently unsupported"
                    } else {
                        "ALTER TABLE WITHOUT VALIDATION is currently unsupported"
                    },
                ));
            }
            AlterTableSpec::OrderBy => {
                // TiDB accepts `ALTER TABLE … ORDER BY …` but never rewrites
                // the rows; with a clustered primary key the storage order is
                // already fixed, so it surfaces warning 1105 and otherwise
                // silently ignores the clause.
                if target.pk_is_clustered() {
                    sealdb_expression::note_warning(
                        ERR_UNKNOWN_ERROR,
                        format!(
                            "ORDER BY ignored as there is a user-defined clustered index in the table '{}'",
                            target.name.o()
                        ),
                    );
                }
            }
            AlterTableSpec::AnalyzePartition { .. } => {
                // TiDB accepts `ALTER TABLE … ANALYZE PARTITION …` and collects
                // no partition statistics here (`ANALYZE TABLE` does), so the
                // statement is a no-op.
            }
            AlterTableSpec::FirstPartition { bound } => {
                crate::partition::first_partition(
                    meta,
                    &snapshot,
                    &stmt.table,
                    bound,
                    current_db,
                    storage,
                )?;
            }
            AlterTableSpec::LastPartition { bound } => {
                crate::partition::last_partition(
                    meta,
                    &snapshot,
                    &stmt.table,
                    bound,
                    current_db,
                    storage,
                )?;
            }
            AlterTableSpec::ReorganizePartition { names, defs } => {
                check_affinity_partition_op(
                    &snapshot,
                    &stmt.table,
                    current_db,
                    "Unsupported REORGANIZE PARTITION of a table with AFFINITY option",
                )?;
                reorganize_partitions(
                    meta,
                    &snapshot,
                    &stmt.table,
                    names,
                    defs,
                    current_db,
                    storage,
                )?;
                // TiDB `ReorganizePartitions`: the affected partitions' stats
                // become stale, so the statement carries a warning.
                sealdb_expression::note_warning(
                    1105,
                    "The statistics of related partitions will be outdated after reorganizing partitions. Please use 'ANALYZE TABLE' statement if you want to update it now",
                );
            }
            AlterTableSpec::AddForeignKey(fk) => {
                add_foreign_key_spec(meta, &snapshot, stmt, fk, current_db)?
            }
            AlterTableSpec::DropForeignKey { name } => {
                drop_foreign_key(meta, &snapshot, stmt, name, current_db)?
            }
            AlterTableSpec::AddCheck {
                name,
                expr,
                enforced,
            } => {
                if !sealdb_meta::enable_check_constraint() {
                    sealdb_expression::note_warning(
                        ERR_UNKNOWN_ERROR,
                        "tidb_enable_check_constraint is off",
                    );
                } else {
                    add_check(
                        meta,
                        &snapshot,
                        stmt,
                        name.as_deref(),
                        expr,
                        *enforced,
                        current_db,
                        storage,
                    )?;
                }
            }
            AlterTableSpec::AlterCheck { name, enforced } => {
                if !sealdb_meta::enable_check_constraint() {
                    sealdb_expression::note_warning(
                        ERR_UNKNOWN_ERROR,
                        "tidb_enable_check_constraint is off",
                    );
                } else {
                    alter_check_enforced(
                        meta, &snapshot, stmt, name, *enforced, current_db, storage,
                    )?;
                }
            }
            AlterTableSpec::DropCheck { name } => {
                if !sealdb_meta::enable_check_constraint() {
                    sealdb_expression::note_warning(
                        ERR_UNKNOWN_ERROR,
                        "tidb_enable_check_constraint is off",
                    );
                } else {
                    drop_check(meta, &snapshot, stmt, name, current_db)?;
                }
            }
            AlterTableSpec::Attributes {
                partition,
                attributes,
            } => alter_attributes(
                meta,
                &snapshot,
                stmt,
                partition.as_deref(),
                attributes.as_deref(),
                current_db,
            )?,
        }
        snapshot = InfoSchema::from_meta(meta)?;
    }
    Ok(())
}

/// `ALTER TABLE t CACHE` / `NOCACHE` (TiDB cached tables).
///
/// A cached table is pinned in TiKV's memory: `SHOW CREATE TABLE` echoes
/// `/* CACHED ON */`, a partitioned table cannot be cached (8242 `'partition
/// mode'`), and a view is not a base table (1347).
fn alter_cache(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &AlterTableStmt,
    cached: bool,
    current_db: &str,
) -> Result<()> {
    let (schema, table) = resolve_name(&stmt.table, current_db)?;
    let db = is
        .schema_by_name(&schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
    let Some(info) = is.table_by_name(&schema, &table) else {
        return Err(Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        ));
    };
    if info.is_view() {
        return Err(Error::new(
            ERR_WRONG_OBJECT,
            format!("'{schema}.{table}' is not BASE TABLE"),
        ));
    }
    if cached && info.partition.is_some() {
        return Err(Error::new(
            ERR_UNSUPPORTED_ON_CACHE_TABLE,
            "'partition mode' is unsupported on cache tables.",
        ));
    }
    if info.cached_table == cached {
        return Ok(());
    }
    let mut updated = info.clone();
    updated.cached_table = cached;
    meta.update_table(db.id, &updated)?;
    meta.gen_schema_version()?;
    Ok(())
}

/// `ALTER TABLE t CONVERT TO CHARACTER SET <charset> [COLLATE <collation>]`.
/// Every string column switches charset; TiDB then re-checks the index keys and
/// reports 1071 when the wider charset pushes one past 3072 bytes.
fn convert_charset(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &AlterTableStmt,
    charset: &str,
    collate: Option<&str>,
    current_db: &str,
) -> Result<()> {
    let (schema, table) = resolve_name(&stmt.table, current_db)?;
    let db = is
        .schema_by_name(&schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
    let Some(info) = is.table_by_name(&schema, &table) else {
        return Err(Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        ));
    };
    let collation = collate
        .map(str::to_string)
        .unwrap_or_else(|| default_collation_for_charset(charset));
    let mut updated = info.clone();
    // TiDB `checkAlterTableCharset` (8200): converting an indexed column to an
    // incompatible collation would have to rewrite its index keys.
    for col in &info.columns {
        if !is_charset_convertible(&col.field_type) {
            continue;
        }
        if col.field_type.collate.eq_ignore_ascii_case(&collation) {
            continue;
        }
        if !compatible_collate(&col.field_type.collate, &collation)
            && is_indexed_column(info, col.name.o())
        {
            return Err(Error::new(
                ERR_UNSUPPORTED_MODIFY_CHARSET,
                format!(
                    "Unsupported converting collation of column '{}' from '{}' to '{}' when index is defined on it.",
                    col.name.o().to_ascii_lowercase(),
                    col.field_type.collate,
                    collation.to_ascii_lowercase()
                ),
            ));
        }
    }
    for col in &mut updated.columns {
        if is_charset_convertible(&col.field_type) {
            col.field_type.charset = charset.to_string();
            col.field_type.collate = collation.clone();
        }
    }
    crate::expr_index::revalidate_index_lengths(&updated)?;
    meta.update_table(db.id, &updated)?;
    meta.gen_schema_version()?;
    Ok(())
}

/// String-like columns whose charset follows a table-level conversion.
fn is_charset_convertible(ft: &FieldType) -> bool {
    use sealdb_types::field_type::*;
    matches!(
        ft.tp,
        TYPE_STRING
            | TYPE_VARCHAR
            | TYPE_VAR_STRING
            | TYPE_TINY_BLOB
            | TYPE_BLOB
            | TYPE_MEDIUM_BLOB
            | TYPE_LONG_BLOB
            | TYPE_ENUM
            | TYPE_SET
    )
}

/// Default collation TiDB picks for a charset in `CONVERT TO CHARACTER SET`.
fn default_collation_for_charset(charset: &str) -> String {
    match charset.to_ascii_lowercase().as_str() {
        "utf8mb4" | "utf8" => format!("{charset}_bin"),
        "latin1" => "latin1_bin".to_string(),
        "ascii" => "ascii_bin".to_string(),
        "gbk" => "gbk_bin".to_string(),
        "binary" => "binary".to_string(),
        other => format!("{other}_bin"),
    }
}

/// `ALTER TABLE t AFFINITY [=] 'table'|'partition'|'none'|''` (TiDB 8266).
fn alter_affinity(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &AlterTableStmt,
    raw: &str,
    current_db: &str,
) -> Result<()> {
    let (schema, table) = resolve_name(&stmt.table, current_db)?;
    let db = is
        .schema_by_name(&schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
    let Some(info) = is.table_by_name(&schema, &table).cloned() else {
        return Err(Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        ));
    };
    if info.is_view() {
        return Err(Error::new(
            ERR_WRONG_OBJECT,
            format!("'{schema}.{table}' is not BASE TABLE"),
        ));
    }
    let value = affinity_setting(raw, false, info.partition.is_some())?;
    if info.affinity == value {
        return Ok(());
    }
    let mut updated = info;
    updated.affinity = value;
    meta.update_table(db.id, &updated)?;
    meta.gen_schema_version()?;
    Ok(())
}

/// Partition maintenance on an `AFFINITY` table is unsupported (8200).
fn check_affinity_partition_op(
    is: &InfoSchema,
    table: &TableName,
    current_db: &str,
    message: &str,
) -> Result<()> {
    let Ok((schema, name)) = resolve_name(table, current_db) else {
        return Ok(());
    };
    if is
        .table_by_name(&schema, &name)
        .is_some_and(|info| info.has_affinity())
    {
        return Err(Error::new(ERR_UNSUPPORTED_DDL_OPERATION, message));
    }
    Ok(())
}

/// Parse TiDB placement attribute text (`key=value[, key=value]`).
fn parse_attributes(attributes: &str) -> Result<Vec<(String, String)>> {
    let mut out: Vec<(String, String)> = Vec::new();
    for pair in attributes.split(',') {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        let Some((key, value)) = pair.split_once('=') else {
            return Err(Error::new(
                ERR_BAD_FIELD,
                format!("invalid attributes '{attributes}', should be in key=value format"),
            ));
        };
        let (key, value) = (key.trim(), value.trim());
        if key.is_empty() || value.is_empty() {
            return Err(Error::new(
                ERR_BAD_FIELD,
                format!("invalid attributes '{attributes}', should be in key=value format"),
            ));
        }
        if let Some(existing) = out
            .iter_mut()
            .find(|(existing, _)| existing.eq_ignore_ascii_case(key))
        {
            existing.1 = value.to_string();
        } else {
            out.push((key.to_string(), value.to_string()));
        }
    }
    Ok(out)
}

/// `ALTER TABLE t [PARTITION p] ATTRIBUTES = '<attrs>'`: store the attribute
/// map on the table or partition (`DEFAULT` clears it).
fn alter_attributes(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &AlterTableStmt,
    partition: Option<&str>,
    attributes: Option<&str>,
    current_db: &str,
) -> Result<()> {
    let (schema, table) = resolve_name(&stmt.table, current_db)?;
    let db = is
        .schema_by_name(&schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
    let Some(mut info) = is.table_by_name(&schema, &table).cloned() else {
        return Err(Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        ));
    };
    let parsed = attributes
        .map(parse_attributes)
        .transpose()?
        .unwrap_or_default();
    match partition {
        Some(pname) => {
            let def = info
                .partition
                .as_mut()
                .and_then(|p| {
                    p.definitions
                        .iter_mut()
                        .find(|def| def.name.l().eq_ignore_ascii_case(pname))
                })
                .ok_or_else(|| {
                    Error::new(
                        ERR_UNKNOWN_PARTITION,
                        format!("Unknown partition '{pname}' in table '{schema}.{table}'"),
                    )
                })?;
            def.attributes = parsed;
        }
        None => info.attributes = parsed,
    }
    meta.update_table(db.id, &info)?;
    meta.gen_schema_version()?;
    Ok(())
}

/// `ALTER TABLE … ALTER COLUMN col SET DEFAULT …` / `DROP DEFAULT`.
fn alter_column_default(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &AlterTableStmt,
    name: &str,
    default: Option<&sealdb_parser::ast::ColumnDefault>,
    current_db: &str,
) -> Result<()> {
    let (schema, table) = resolve_name(&stmt.table, current_db)?;
    let db = is
        .schema_by_name(&schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
    let mut info = is.table_by_name(&schema, &table).cloned().ok_or_else(|| {
        Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        )
    })?;
    let Some(pos) = info
        .columns
        .iter()
        .position(|c| c.name.o().eq_ignore_ascii_case(name))
    else {
        return Err(Error::new(
            ERR_BAD_FIELD,
            format!("Unknown column '{name}' in '{table}'"),
        ));
    };
    if let Some(default) = default {
        let field_type = info.columns[pos].field_type.clone();
        // A sequence default is integer-only (8228).
        let sequence_default = crate::create_table::is_sequence_default_expr(&default.text);
        if sequence_default {
            crate::create_table::validate_sequence_default_type(name, &field_type)?;
        }
        // A parenthesized function default keeps its body and is evaluated per
        // row (`DefaultIsExpr`).
        let expr_default = default.is_expr.then(|| default.text.clone());
        let stored = match &expr_default {
            Some(text) => Some(text.clone()),
            None => {
                let default = normalize_default(&field_type, &default.text);
                if !sequence_default {
                    validate_default_literal(name, &field_type, Some(&default))?;
                    validate_default_fsp(name, &field_type, Some(&default))?;
                }
                // A literal default on BLOB/TEXT/JSON is 1101 in strict mode
                // (outside it the default is dropped).
                crate::create_table::normalize_lob_default(name, &field_type, Some(default))?
            }
        };
        info.columns[pos].default_expr = stored;
        info.columns[pos].default_is_expr = expr_default.is_some();
        info.columns[pos].no_default = false;
    } else {
        // TiDB `ALTER COLUMN … DROP DEFAULT` leaves the column without any
        // default at all: `INSERT` omitting it is 1364 even when nullable.
        info.columns[pos].default_expr = None;
        info.columns[pos].origin_default_expr = None;
        info.columns[pos].default_is_expr = false;
        info.columns[pos].no_default = true;
    }
    meta.update_table(db.id, &info)?;
    meta.gen_schema_version()?;
    Ok(())
}

/// `ALTER TABLE … TTL = …` / `TTL_ENABLE = …` / `TTL_JOB_INTERVAL = …`.
fn alter_ttl(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &AlterTableStmt,
    expr: Option<&str>,
    enable: Option<bool>,
    job_interval: Option<&str>,
    current_db: &str,
) -> Result<()> {
    let (schema, table) = resolve_name(&stmt.table, current_db)?;
    let db = is
        .schema_by_name(&schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
    let mut info = is.table_by_name(&schema, &table).cloned().ok_or_else(|| {
        Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        )
    })?;
    if let Some(expr) = expr {
        crate::create_table::validate_ttl_primary_key(&info)?;
        let column = ttl_column_name(expr);
        let Some(col) = info
            .columns
            .iter()
            .find(|c| c.name.o().eq_ignore_ascii_case(&column))
        else {
            return Err(Error::new(
                ERR_BAD_FIELD,
                format!("Unknown column '{column}' in 'TTL config'"),
            ));
        };
        if !is_temporal_type(col.field_type.tp) {
            return Err(Error::new(
                ERR_TTL_INVALID_COLUMN,
                format!(
                    "Field '{column}' is of a not supported type for TTL config, \
                     expect DATETIME, DATE or TIMESTAMP"
                ),
            ));
        }
        if referenced_by_foreign_key(is, &table) {
            return Err(Error::new(
                ERR_TTL_FK_REFERENCED,
                "Set TTL for a table referenced by foreign key is not allowed",
            ));
        }
        let ttl = info.ttl.get_or_insert_with(|| sealdb_meta::TtlInfo {
            expr: expr.to_string(),
            enable: true,
            job_interval: "1h".to_string(),
        });
        ttl.expr = expr.to_string();
    }
    let Some(ttl) = info.ttl.as_mut() else {
        let name = if enable.is_some() {
            "TTL_ENABLE"
        } else {
            "TTL_JOB_INTERVAL"
        };
        return Err(Error::new(
            ERR_TTL_NO_CONFIG,
            format!("Cannot set {name} on a table without TTL config"),
        ));
    };
    if let Some(enable) = enable {
        ttl.enable = enable;
    }
    if let Some(interval) = job_interval {
        ttl.job_interval = interval.to_string();
    }
    meta.update_table(db.id, &info)?;
    meta.gen_schema_version()?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn add_column(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &AlterTableStmt,
    column: &sealdb_parser::ast::ColumnDef,
    position: &ColumnPosition,
    if_not_exists: bool,
    current_db: &str,
    storage: &dyn Storage,
) -> Result<()> {
    let (schema, table) = resolve_name(&stmt.table, current_db)?;
    let db = is
        .schema_by_name(&schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
    let mut info = is.table_by_name(&schema, &table).cloned().ok_or_else(|| {
        Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        )
    })?;
    if info
        .columns
        .iter()
        .any(|c| c.name.o().eq_ignore_ascii_case(&column.name))
    {
        if if_not_exists {
            return Ok(());
        }
        return Err(Error::new(
            ERR_DUP_FIELDNAME,
            format!("Duplicate column name '{}'", column.name),
        ));
    }
    validate_column_name(&column.name)?;
    // TiDB `checkAddColumn`: an existing table cannot gain an AUTO_INCREMENT
    // column through ALTER TABLE (8200).
    if column.auto_increment {
        return Err(Error::new(
            ERR_UNSUPPORTED_DDL_OPERATION,
            format!(
                "unsupported add column '{}' constraint AUTO_INCREMENT when altering '{schema}.{table}'",
                column.name
            ),
        ));
    }
    info.max_col_id += 1;
    let insert_at = column_insert_index(&info, position)?;
    let mut new_col = ColumnInfo::new(
        info.max_col_id,
        insert_at as i32,
        column.name.clone(),
        field_type_from_name_with_binary(&column.type_name, &column.binary_literal_members)?,
    );
    // Column charset/collation behave like `CREATE TABLE`: an explicit charset
    // pins its default collation, otherwise the table's charset is inherited.
    if let Some(charset) = &column.charset {
        new_col.field_type.charset = charset.to_ascii_lowercase();
        new_col.field_type.collate =
            sealdb_parser::charset::Collation::default_for_charset(charset).name;
    }
    if let Some(collate) = &column.collate {
        let parsed = sealdb_parser::charset::Collation::parse(collate);
        new_col.field_type.charset = parsed.charset;
        new_col.field_type.collate = parsed.name;
    }
    if column.charset.is_none()
        && column.collate.is_none()
        && new_col.field_type.charset != "binary"
        && new_col.field_type.is_character_type()
        && !info.charset.is_empty()
    {
        new_col.field_type.charset = info.charset.clone();
        new_col.field_type.collate = info.collate.clone();
    }
    // TiDB `OverwriteCollationWithBinaryFlag`: the MySQL `BINARY` attribute
    // pins the charset's `_bin` collation unless charset and collation were
    // both spelled out.
    if column.binary_attr
        && !(column.charset.is_some() && column.collate.is_some())
        && new_col.field_type.is_character_type()
    {
        let charset = new_col.field_type.charset.clone();
        new_col.field_type.collate =
            sealdb_parser::charset::Collation::default_for_charset(&charset).name;
    }
    if column.zerofill {
        new_col.field_type.flag |= 64; // MySQL zerofillFlag
        new_col.field_type.unsigned = true;
        new_col.field_type.flag |= 32;
    }
    crate::create_table::adjust_lob_tier(&mut new_col.field_type, &column.type_name);
    // TiDB `columnDefToCol` → `checkColumnFieldLength`: over-long columns are an
    // error in strict mode and widen to TEXT/BLOB with warning 1246 otherwise.
    crate::create_table::check_varchar_max_length(new_col.name.o(), &mut new_col.field_type)?;
    // A sequence default cannot be used for a newly added column: the existing
    // rows have no value to backfill from it (8230).
    if column
        .default
        .as_ref()
        .is_some_and(|default| crate::create_table::is_sequence_default_expr(&default.text))
    {
        return Err(Error::new(
            ERR_UNSUPPORTED_USING_SEQUENCE_AS_DEFAULT_VALUE,
            format!(
                "Unsupported using sequence as default value in add column '{}'",
                column.name
            ),
        ));
    }
    // A parenthesized expression default must be replica-safe (TiDB 1674);
    // `ALTER TABLE … ADD COLUMN … DEFAULT (uuid())` is rejected before any row
    // is rewritten.
    // A function-call default keeps its body: TiDB marks the column
    // `DefaultIsExpr` and prints it back inside parentheses.
    let expr_default = column
        .default
        .as_ref()
        .filter(|default| default.is_expr)
        .map(|default| default.text.clone());
    let raw_default = column.default.as_ref().map(|default| default.text.as_str());
    if let Some(text) = &expr_default {
        // TiDB's ADD COLUMN path only accepts the two replica-safe shapes it
        // can evaluate on the TiKV side (`date_format`/`str_to_date`);
        // every other function is rejected as binlog-unsafe (1674).
        let top = text
            .split('(')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if !matches!(top.as_str(), "date_format" | "str_to_date") {
            return Err(Error::new(
                1674,
                "Statement is unsafe because it uses a system function that may \
                 return a different value on the slave",
            ));
        }
        // Safe shapes still go through the function whitelist (3770 for a
        // disallowed argument, e.g. an unsupported DATE_FORMAT pattern).
        let expr = sealdb_parser::sqlparser_bridge::lower::parse_expr(text)?;
        sealdb_parser::sqlparser_bridge::lower::validate_default_func_expr(&column.name, &expr)?;
    } else if let Some(default) = raw_default {
        crate::create_table::validate_default_expr_any(default)?;
    }
    // Normalize a literal default to the column type (TiDB rounds temporal
    // defaults to the column's fractional precision at DDL time).
    new_col.default_expr = match (&expr_default, raw_default) {
        (Some(text), _) => Some(text.clone()),
        (None, Some(default)) => crate::create_table::normalize_lob_default(
            &column.name,
            &new_col.field_type,
            Some(crate::create_table::normalize_expression_default(
                &normalize_default(&new_col.field_type, default),
            )),
        )?,
        (None, None) => None,
    };
    new_col.default_is_expr = expr_default.is_some();
    new_col.auto_random = column.auto_random;
    // TiDB `validateCommentLength` for the new column's comment (1629).
    new_col.comment = crate::create_table::validate_comment_length(
        ERR_TOO_LONG_FIELD_COMMENT,
        "field",
        &new_col.name.o().to_lowercase(),
        column.comment.as_deref(),
        1024,
    )?;
    if let Some(generated) = &column.generated {
        let parsed = validate_generated_expr(&column.name, &generated.expr)?;
        crate::create_table::validate_generated_json_args(&parsed, &info.columns)?;
        if generated.stored {
            return Err(unsupported_generated(
                "Adding generated stored column through ALTER TABLE",
            ));
        }
        new_col.generated_expr = Some(generated.expr.clone());
        new_col.generated_stored = generated.stored;
    }
    if column.not_null {
        new_col.field_type.flag |= sealdb_types::field_type::NOT_NULL_FLAG;
    }
    // TiDB `decodeEnumSetBinaryLiteralToUTF8` for `ADD COLUMN`.
    crate::create_table::decode_enum_set_binary_literals(&mut new_col.field_type);
    validate_display_width(new_col.name.o(), &new_col.field_type)?;
    if !new_col.default_is_expr {
        validate_default_literal(
            new_col.name.o(),
            &new_col.field_type,
            new_col.default_expr.as_deref(),
        )?;
        validate_default_fsp(
            new_col.name.o(),
            &new_col.field_type,
            new_col.default_expr.as_deref(),
        )?;
    }
    crate::create_table::validate_on_update(
        new_col.name.o(),
        &new_col.field_type,
        column.on_update.as_deref(),
    )?;
    new_col.on_update_expr = column.on_update.as_deref().and_then(|expr| {
        crate::create_table::canonical_temporal_default(&new_col.field_type, expr)
    });
    crate::create_table::check_column_attributes(new_col.name.o(), &new_col.field_type)?;
    if info.columns.len() >= 1017 {
        return Err(Error::new(ERR_TOO_MANY_FIELDS, "Too many columns"));
    }
    let new_id = new_col.id;
    let default_value = column_default_datum(&new_col)?;
    // Existing rows were written before this column existed, so decode them
    // with the pre-ALTER layout (offsets in `info` already include the new
    // column and would mis-map the stored values).
    let old_types = info.col_field_types();
    info.columns.insert(insert_at, new_col);
    recompute_column_offsets(&mut info);
    validate_generated_auto_increment(&info.columns, Some(&column.name))?;
    validate_generated_column_refs(&info.columns, Some(&column.name))?;
    meta.update_table(db.id, &info)?;
    meta.gen_schema_version()?;
    if let Some(value) = default_value {
        backfill_added_column(storage, &info, &old_types, new_id, value)?;
    } else if info
        .columns
        .iter()
        .any(|c| c.id == new_id && c.generated_expr.is_some())
    {
        backfill_generated_columns(storage, &info, &old_types, &[new_id])?;
    }
    Ok(())
}

/// Evaluate a `DEFAULT <expr>` body for a freshly added column.
fn column_default_datum(col: &ColumnInfo) -> Result<Option<sealdb_types::Datum>> {
    let Some(text) = col.default_expr.as_deref() else {
        return Ok(None);
    };
    let expr = sealdb_parser::sqlparser_bridge::lower::parse_expr(text)?;
    let value = sealdb_expression::with_default_expr_eval(|| {
        sealdb_expression::eval_expr_with_row(&expr, &[], &[])
    })?;
    let value = value.cast(&col.field_type)?;
    // An ENUM/SET default must name a declared member (or a `,`-separated
    // SET combination); anything else truncates to the empty value and is an
    // error in strict mode, exactly like an INSERT of that label.
    if matches!(col.field_type.tp, TYPE_ENUM | TYPE_SET)
        && let sealdb_types::Datum::Bytes(bytes) = &value
        && !bytes.is_empty()
        && col.field_type.enum_set_number(bytes) == 0
    {
        if strict_sql_mode() {
            return Err(Error::new(
                sealdb_errno::ERR_WARN_DATA_TRUNCATED,
                "Data truncated for column '%s' at row %d",
            ));
        }
        return Ok(Some(sealdb_types::Datum::Enum(sealdb_types::EnumValue {
            label: Vec::new(),
            number: 0,
        })));
    }
    // Rows persist an ENUM's member index / a SET's bitmask, so the default
    // keeps both halves (`Datum::cast` yields the label text).
    if matches!(col.field_type.tp, TYPE_ENUM | TYPE_SET)
        && !matches!(value, sealdb_types::Datum::Enum(_))
    {
        let label = value.as_bytes();
        let number = col.field_type.enum_set_number(&label);
        return Ok(Some(sealdb_types::Datum::Enum(sealdb_types::EnumValue {
            label,
            number,
        })));
    }
    Ok(Some(value))
}

/// `ALTER TABLE … ADD COLUMN … DEFAULT x` fills existing rows with `x`
/// (TiDB/MySQL expose the default for rows written before the column existed).
fn backfill_added_column(
    storage: &dyn Storage,
    info: &TableInfo,
    types: &[(i64, sealdb_types::FieldType)],
    col_id: i64,
    value: sealdb_types::Datum,
) -> Result<()> {
    let mut txn = storage.begin()?;
    for physical_id in info.physical_ids() {
        let start = gen_table_record_prefix(physical_id);
        let end = next_prefix(start.as_bytes());
        let pairs = txn.scan(start.as_bytes(), &end)?;
        for (key, raw) in pairs {
            let decoded = decode_row(&raw, types);
            if decoded.iter().any(|(id, _)| *id == col_id) {
                continue;
            }
            let mut col_ids: Vec<i64> = decoded.iter().map(|(id, _)| *id).collect();
            let mut values: Vec<sealdb_types::Datum> =
                decoded.into_iter().map(|(_, v)| v).collect();
            col_ids.push(col_id);
            values.push(value.clone());
            txn.set(&key, &encode_row(&col_ids, &values))?;
        }
    }
    txn.commit()
}

/// Cast a generated-column value for storage. Generated columns always take
/// the charset-replacement form (`?`) instead of failing on characters the
/// column charset cannot represent.
fn cast_generated_value(
    value: sealdb_types::Datum,
    col: &ColumnInfo,
) -> Result<sealdb_types::Datum> {
    let out = value.cast(&col.field_type)?;
    if !col.field_type.is_character_type() {
        return Ok(out);
    }
    let charset = col.field_type.charset.to_ascii_lowercase();
    if charset == "binary" {
        return Ok(out);
    }
    let sealdb_types::Datum::Bytes(bytes) = &out else {
        return Ok(out);
    };
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Ok(out);
    };
    let converted: String = text
        .chars()
        .map(|ch| {
            let representable = match charset.as_str() {
                "ascii" => ch.is_ascii(),
                "utf8" => ch.len_utf8() <= 3,
                "gbk" => {
                    ch.is_ascii()
                        || sealdb_parser::charset::encoding_gbk::UNICODE_GBK_SUBSET
                            .iter()
                            .any(|(c, _)| *c == ch)
                }
                _ => true,
            };
            if representable { ch } else { '?' }
        })
        .collect();
    Ok(sealdb_types::Datum::Bytes(converted.into_bytes()))
}

/// Backfill newly added expression-index hidden columns.
///
/// `types` is the layout of rows already on disk (without the new columns);
/// every missing column is evaluated from the decoded row and appended.
pub(crate) fn backfill_generated_columns(
    storage: &dyn Storage,
    info: &TableInfo,
    types: &[(i64, FieldType)],
    new_col_ids: &[i64],
) -> Result<()> {
    let mut pending = Vec::with_capacity(new_col_ids.len());
    for id in new_col_ids {
        let col = info
            .columns
            .iter()
            .find(|c| c.id == *id)
            .ok_or_else(|| Error::new(ERR_BAD_FIELD, format!("unknown column id {id}")))?;
        let Some(text) = col.generated_expr.as_deref() else {
            continue;
        };
        let expr = sealdb_parser::sqlparser_bridge::lower::parse_expr(text)?;
        pending.push((*id, col, expr));
    }
    if pending.is_empty() {
        return Ok(());
    }
    let schema: Vec<String> = info
        .columns
        .iter()
        .map(|c| c.name.o().to_string())
        .collect();
    let offset_of = |id: i64| {
        info.columns
            .iter()
            .position(|c| c.id == id)
            .unwrap_or(usize::MAX)
    };
    let mut txn = storage.begin()?;
    for physical_id in info.physical_ids() {
        let start = gen_table_record_prefix(physical_id);
        let end = next_prefix(start.as_bytes());
        let pairs = txn.scan(start.as_bytes(), &end)?;
        for (key, raw) in pairs {
            let decoded = decode_row(&raw, types);
            let present = |id: i64| decoded.iter().any(|(d, _)| *d == id);
            if pending.iter().all(|(id, _, _)| present(*id)) {
                continue;
            }
            // Full-width row values in column-offset order, so a generated
            // expression sees the same layout it sees on INSERT.
            let mut values = vec![sealdb_types::Datum::Null; info.columns.len()];
            for (id, v) in &decoded {
                let offset = offset_of(*id);
                if offset < values.len() {
                    values[offset] = v.clone();
                }
            }
            let mut col_ids: Vec<i64> = decoded.iter().map(|(id, _)| *id).collect();
            let mut out: Vec<sealdb_types::Datum> = decoded.into_iter().map(|(_, v)| v).collect();
            for (id, col, expr) in &pending {
                if col_ids.contains(id) {
                    continue;
                }
                let value = sealdb_expression::eval_expr_with_row(expr, &schema, &values)?;
                let value = cast_generated_value(value, col)?;
                values[offset_of(*id)] = value.clone();
                col_ids.push(*id);
                out.push(value);
            }
            txn.set(&key, &encode_row(&col_ids, &out))?;
        }
    }
    txn.commit()
}

/// Recompute the materialised values of every generated column after one of
/// their expressions changed. TiDB reads VIRTUAL columns lazily; this engine
/// stores them, so the rows must be rewritten (dependent generated columns are
/// evaluated in offset order and see the new value).
fn recompute_generated_rows(storage: &dyn Storage, info: &TableInfo) -> Result<()> {
    let mut pending = Vec::new();
    for col in &info.columns {
        let Some(text) = col.generated_expr.as_deref() else {
            continue;
        };
        let expr = sealdb_parser::sqlparser_bridge::lower::parse_expr(text)?;
        pending.push((col.offset as usize, col, expr));
    }
    if pending.is_empty() {
        return Ok(());
    }
    pending.sort_by_key(|(offset, ..)| *offset);
    let schema: Vec<String> = info
        .columns
        .iter()
        .map(|c| c.name.o().to_string())
        .collect();
    let types = info.col_field_types();
    let mut txn = storage.begin()?;
    for physical_id in info.physical_ids() {
        let start = gen_table_record_prefix(physical_id);
        let end = next_prefix(start.as_bytes());
        let pairs = txn.scan(start.as_bytes(), &end)?;
        for (key, raw) in pairs {
            let decoded = decode_row(&raw, &types);
            let mut values = vec![sealdb_types::Datum::Null; info.columns.len()];
            for (id, v) in &decoded {
                if let Some(pos) = info.columns.iter().position(|c| c.id == *id) {
                    values[pos] = v.clone();
                }
            }
            for (offset, col, expr) in &pending {
                if *offset >= values.len() {
                    continue;
                }
                let value = sealdb_expression::eval_expr_with_row(expr, &schema, &values)?;
                values[*offset] = value.cast(&col.field_type)?;
            }
            let col_ids: Vec<i64> = info.columns.iter().map(|c| c.id).collect();
            txn.set(&key, &encode_row(&col_ids, &values))?;
        }
    }
    txn.commit()
}

/// Whether the table's partitioning expression uses `name` (TiDB refuses to
/// drop or rename such a column: 3855).
fn used_by_partition_function(info: &TableInfo, name: &str) -> bool {
    let Some(part) = &info.partition else {
        return false;
    };
    if part
        .columns
        .iter()
        .any(|c| c.o().eq_ignore_ascii_case(name))
    {
        return true;
    }
    !part.expr.is_empty() && references_identifier(&part.expr, name)
}

/// Whether an expression index key part depends on `name`: the part is backed
/// by a hidden generated column whose expression references the column. TiDB
/// reports this before the plain generated-column dependency (3837 vs 3108).
fn has_dependent_expression_index(info: &TableInfo, name: &str) -> bool {
    info.indices.iter().any(|idx| {
        idx.columns.iter().any(|part| {
            info.columns
                .iter()
                .find(|col| col.hidden && col.name.o().eq_ignore_ascii_case(part.name.o()))
                .and_then(|col| col.generated_expr.as_deref())
                .is_some_and(|expr| references_identifier(expr, name))
        })
    })
}

/// Whether a generated column depends on `name`.
fn has_dependent_generated_column(info: &TableInfo, name: &str) -> bool {
    info.columns.iter().any(|col| {
        col.generated_expr
            .as_deref()
            .is_some_and(|expr| references_identifier(expr, name))
    })
}

fn partition_column_dependency(name: &str) -> Error {
    Error::new(
        ERR_DEPENDENT_BY_PARTITION_FUNCTIONAL,
        format!(
            "Column '{name}' has a partitioning function dependency and cannot be dropped or renamed"
        ),
    )
}

fn expression_index_dependency(name: &str) -> Error {
    Error::new(
        ERR_COLUMN_HAS_EXPRESSION_INDEX_DEPENDENT,
        format!(
            "Column '{name}' has an expression index dependency and cannot be dropped or renamed"
        ),
    )
}

/// TiDB `ErrColumnReferencedByPartialIndex` (8272): a column used by a partial
/// index predicate cannot be dropped, changed or modified.
fn partial_index_dependency(info: &TableInfo, name: &str) -> Option<Error> {
    info.indices.iter().find_map(|idx| {
        let predicate = idx.where_clause.as_deref()?;
        references_identifier(predicate, name).then(|| {
            Error::new(
                ERR_COLUMN_REFERENCED_BY_PARTIAL_INDEX,
                format!(
                    "Cannot drop, change or modify column '{name}': it is referenced in partial \
                     index '{}'",
                    idx.name.o()
                ),
            )
        })
    })
}

fn generated_column_dependency(name: &str) -> Error {
    Error::new(
        ERR_DEPENDENT_BY_GENERATED_COLUMN,
        format!("Column '{name}' has a generated column dependency."),
    )
}

/// TiDB `ErrUnsupportedOnGeneratedColumn` with the reason TiDB prints, e.g.
/// `'Changing the STORED status' is not supported for generated columns.`
pub(crate) fn unsupported_generated(reason: &str) -> Error {
    Error::new(
        ERR_UNSUPPORTED_ON_GENERATED_COLUMN,
        format!("'{reason}' is not supported for generated columns."),
    )
}

/// Do two generated-column expressions denote the same computation? TiDB
/// compares the restored expression text, so `(a+1)` and `(a + 1)` are equal
/// while `` (`a` + 1) `` and `(a + 2)` are not.
fn same_generated_expr(left: &str, right: &str) -> bool {
    fn canonical(expr: &str) -> String {
        expr.chars()
            .filter(|c| !c.is_whitespace() && *c != '`')
            .flat_map(char::to_lowercase)
            .collect()
    }
    canonical(left) == canonical(right)
}

/// Is `name` part of any index key?
/// TiDB `collate.CompatibleCollate`: two collations whose stored data can be
/// reinterpreted without rewriting rows or index keys.
fn compatible_collate(a: &str, b: &str) -> bool {
    let a = a.to_ascii_lowercase();
    let b = b.to_ascii_lowercase();
    let general = |c: &str| c == "utf8mb4_general_ci" || c == "utf8_general_ci";
    let bin = |c: &str| c == "utf8mb4_bin" || c == "utf8_bin" || c == "latin1_bin";
    let unicode = |c: &str| c == "utf8mb4_unicode_ci" || c == "utf8_unicode_ci";
    (general(&a) && general(&b)) || (bin(&a) && bin(&b)) || (unicode(&a) && unicode(&b)) || a == b
}

fn is_indexed_column(info: &TableInfo, name: &str) -> bool {
    info.indices.iter().any(|idx| {
        idx.columns
            .iter()
            .any(|c| c.name.o().eq_ignore_ascii_case(name))
    })
}

/// `ALTER TABLE … ADD [CONSTRAINT name] CHECK (expr) [[NOT] ENFORCED]`.
#[allow(clippy::too_many_arguments)]
fn add_check(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &AlterTableStmt,
    name: Option<&str>,
    expr: &str,
    enforced: bool,
    current_db: &str,
    storage: &dyn Storage,
) -> Result<()> {
    let (schema, table) = resolve_name(&stmt.table, current_db)?;
    let db = is
        .schema_by_name(&schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
    let mut info = is.table_by_name(&schema, &table).cloned().ok_or_else(|| {
        Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        )
    })?;
    let name = match name.filter(|name| !name.is_empty()) {
        Some(name) => name.to_string(),
        None => next_check_constraint_name(&info),
    };
    let existing: Vec<String> = info.checks.iter().map(|check| check.name.clone()).collect();
    let def = CheckDef {
        name: Some(name.clone()),
        expr: expr.to_string(),
        enforced,
        column: None,
    };
    let check = make_check_constraint(&info, &name, &def, &existing, true)?;
    if enforced {
        validate_existing_rows(storage, &info, std::slice::from_ref(&check))?;
    }
    info.checks.push(check);
    meta.update_table(db.id, &info)?;
    meta.gen_schema_version()?;
    Ok(())
}

/// `ALTER TABLE … ALTER CONSTRAINT name [[NOT] ENFORCED]`.
fn alter_check_enforced(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &AlterTableStmt,
    name: &str,
    enforced: bool,
    current_db: &str,
    storage: &dyn Storage,
) -> Result<()> {
    let (schema, table) = resolve_name(&stmt.table, current_db)?;
    let db = is
        .schema_by_name(&schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
    let mut info = is.table_by_name(&schema, &table).cloned().ok_or_else(|| {
        Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        )
    })?;
    let Some(pos) = info
        .checks
        .iter()
        .position(|check| check.name.eq_ignore_ascii_case(name))
    else {
        return Err(unknown_constraint(name));
    };
    if enforced && !info.checks[pos].enforced {
        let mut check = info.checks[pos].clone();
        check.enforced = true;
        validate_existing_rows(storage, &info, std::slice::from_ref(&check))?;
    }
    info.checks[pos].enforced = enforced;
    meta.update_table(db.id, &info)?;
    meta.gen_schema_version()?;
    Ok(())
}

/// `ALTER TABLE … DROP CONSTRAINT name`.
fn drop_check(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &AlterTableStmt,
    name: &str,
    current_db: &str,
) -> Result<()> {
    let (schema, table) = resolve_name(&stmt.table, current_db)?;
    let db = is
        .schema_by_name(&schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
    let mut info = is.table_by_name(&schema, &table).cloned().ok_or_else(|| {
        Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        )
    })?;
    let Some(pos) = info
        .checks
        .iter()
        .position(|check| check.name.eq_ignore_ascii_case(name))
    else {
        return Err(unknown_constraint(name));
    };
    info.checks.remove(pos);
    meta.update_table(db.id, &info)?;
    meta.gen_schema_version()?;
    Ok(())
}

fn unknown_constraint(name: &str) -> Error {
    Error::new(
        ERR_CONSTRAINT_DOES_NOT_EXIST,
        format!("Constraint '{name}' does not exist."),
    )
}

/// Evaluate `checks` against every stored row and report the first violation
/// (3819). Used when a constraint is added or turned ENFORCED, and mirrors the
/// DML-time enforcement.
fn validate_existing_rows(
    storage: &dyn Storage,
    info: &TableInfo,
    checks: &[sealdb_meta::CheckConstraint],
) -> Result<()> {
    let types = info.col_field_types();
    let names: Vec<String> = info
        .columns
        .iter()
        .map(|c| c.name.o().to_string())
        .collect();
    let mut physical_ids = vec![info.id];
    if let Some(part) = &info.partition {
        physical_ids = part.definitions.iter().map(|def| def.id).collect();
    }
    let mut txn = storage.begin()?;
    for id in physical_ids {
        let start = gen_table_record_prefix(id);
        let end = next_prefix(start.as_bytes());
        for (_, raw) in txn.scan(start.as_bytes(), &end)? {
            let decoded = decode_row(&raw, &types);
            let mut by_id: std::collections::HashMap<i64, sealdb_types::Datum> =
                decoded.into_iter().collect();
            let values: Vec<sealdb_types::Datum> = info
                .columns
                .iter()
                .map(|column| {
                    by_id
                        .remove(&column.id)
                        .unwrap_or(sealdb_types::Datum::Null)
                })
                .collect();
            for check in checks {
                if !check.enforced {
                    continue;
                }
                let Ok(expr) = sealdb_parser::sqlparser_bridge::lower::parse_expr(&check.expr)
                else {
                    continue;
                };
                let Ok(datum) = sealdb_expression::eval_expr_with_row(&expr, &names, &values)
                else {
                    continue;
                };
                if sealdb_expression::truthy(&datum) == Some(false) {
                    return Err(Error::new(
                        ERR_CHECK_CONSTRAINT_VIOLATED,
                        format!("Check constraint '{}' is violated.", check.name),
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Apply `ALTER TABLE … [ADD|ALTER|DROP] CONSTRAINT` specs to a session-local
/// temporary table (whose metadata lives in the session, not the catalog).
/// Returns `false` when the statement carries any other kind of spec.
pub fn apply_temp_check_specs(
    info: &mut TableInfo,
    specs: &[AlterTableSpec],
    storage: &dyn Storage,
) -> Result<bool> {
    if specs.is_empty()
        || specs.iter().any(|spec| {
            !matches!(
                spec,
                AlterTableSpec::AddCheck { .. }
                    | AlterTableSpec::AlterCheck { .. }
                    | AlterTableSpec::DropCheck { .. }
                    | AlterTableSpec::Algorithm(_)
                    | AlterTableSpec::Lock(_)
            )
        })
    {
        return Ok(false);
    }
    for spec in specs {
        match spec {
            AlterTableSpec::AddCheck {
                name,
                expr,
                enforced,
            } => {
                if !sealdb_meta::enable_check_constraint() {
                    sealdb_expression::note_warning(
                        ERR_UNKNOWN_ERROR,
                        "tidb_enable_check_constraint is off",
                    );
                    continue;
                }
                let name = match name.as_deref().filter(|name| !name.is_empty()) {
                    Some(name) => name.to_string(),
                    None => next_check_constraint_name(info),
                };
                let existing: Vec<String> =
                    info.checks.iter().map(|check| check.name.clone()).collect();
                let def = CheckDef {
                    name: Some(name.clone()),
                    expr: expr.clone(),
                    enforced: *enforced,
                    column: None,
                };
                let check = make_check_constraint(info, &name, &def, &existing, true)?;
                if *enforced {
                    validate_existing_rows(storage, info, std::slice::from_ref(&check))?;
                }
                info.checks.push(check);
            }
            AlterTableSpec::AlterCheck { name, enforced } => {
                if !sealdb_meta::enable_check_constraint() {
                    sealdb_expression::note_warning(
                        ERR_UNKNOWN_ERROR,
                        "tidb_enable_check_constraint is off",
                    );
                    continue;
                }
                let Some(pos) = info
                    .checks
                    .iter()
                    .position(|check| check.name.eq_ignore_ascii_case(name))
                else {
                    return Err(unknown_constraint(name));
                };
                if *enforced && !info.checks[pos].enforced {
                    let mut check = info.checks[pos].clone();
                    check.enforced = true;
                    validate_existing_rows(storage, info, std::slice::from_ref(&check))?;
                }
                info.checks[pos].enforced = *enforced;
            }
            AlterTableSpec::DropCheck { name } => {
                if !sealdb_meta::enable_check_constraint() {
                    sealdb_expression::note_warning(
                        ERR_UNKNOWN_ERROR,
                        "tidb_enable_check_constraint is off",
                    );
                    continue;
                }
                let Some(pos) = info
                    .checks
                    .iter()
                    .position(|check| check.name.eq_ignore_ascii_case(name))
                else {
                    return Err(unknown_constraint(name));
                };
                info.checks.remove(pos);
            }
            _ => {}
        }
    }
    Ok(true)
}

/// Whether `check`'s expression references `column` (case-insensitively).
fn check_uses_column(check: &sealdb_meta::CheckConstraint, column: &str) -> bool {
    let Ok(expr) = sealdb_parser::sqlparser_bridge::lower::parse_expr(&check.expr) else {
        return false;
    };
    expr.referenced_columns()
        .iter()
        .any(|(_, name)| name.eq_ignore_ascii_case(column))
}

/// Whether `check` was declared on `column` (a column-level constraint).
fn check_is_on_column(check: &sealdb_meta::CheckConstraint, column: &str) -> bool {
    check
        .column
        .as_deref()
        .is_some_and(|name| name.eq_ignore_ascii_case(column))
}

fn check_column_dependency(constraint: &str, column: &str) -> Error {
    Error::new(
        ERR_DROP_COLUMN_WITH_CHECK_CONSTRAINT,
        format!(
            "Check constraint '{constraint}' uses column '{column}', hence column cannot be dropped or renamed."
        ),
    )
}

#[allow(clippy::too_many_arguments)]
fn drop_column(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &AlterTableStmt,
    name: &str,
    if_exists: bool,
    current_db: &str,
    multi_spec: bool,
    storage: &dyn Storage,
) -> Result<()> {
    let (schema, table) = resolve_name(&stmt.table, current_db)?;
    let db = is
        .schema_by_name(&schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
    let mut info = is.table_by_name(&schema, &table).cloned().ok_or_else(|| {
        Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        )
    })?;
    // Hidden (expression-index) columns are not addressable: TiDB does not
    // find them by name, so `DROP COLUMN _V$_…` reports "doesn't exist".
    let Some(pos) = info
        .columns
        .iter()
        .position(|c| !c.hidden && c.name.o().eq_ignore_ascii_case(name))
    else {
        if if_exists {
            // TiDB notes the missing column (1091) instead of failing.
            sealdb_expression::note_message(
                ERR_CANT_DROP_FIELD_OR_KEY,
                format!("Can't DROP '{name}'; check that column/key exists"),
            );
            return Ok(());
        }
        return Err(Error::new(
            ERR_CANT_DROP_FIELD_OR_KEY,
            format!("Can't DROP '{name}'; check that column/key exists"),
        ));
    };
    // TiDB `getCheckConstraints`: a column-level CHECK is dropped together with
    // its column, a table-level one that references it refuses the drop (3959).
    if let Some(check) = info
        .checks
        .iter()
        .find(|check| check_uses_column(check, name) && !check_is_on_column(check, name))
    {
        return Err(check_column_dependency(&check.name, name));
    }
    if used_by_partition_function(&info, name) {
        return Err(partition_column_dependency(name));
    }
    if let Some(err) = partial_index_dependency(&info, name) {
        return Err(err);
    }
    if has_dependent_expression_index(&info, name) {
        return Err(expression_index_dependency(name));
    }
    if has_dependent_generated_column(&info, name) {
        return Err(generated_column_dependency(name));
    }
    if info.pk_is_handle
        && info
            .handle_column()
            .is_some_and(|handle| handle.id == info.columns[pos].id)
    {
        // TiDB `ErrUnsupportedPKHandle` (8200).
        return Err(Error::new(
            ERR_UNSUPPORTED_DDL_OPERATION,
            "Unsupported drop integer primary key",
        ));
    }
    if info.ttl.as_ref().is_some_and(|ttl| {
        crate::create_table::ttl_column_name(&ttl.expr).eq_ignore_ascii_case(name)
    }) {
        return Err(Error::new(
            ERR_TTL_DROP_COLUMN,
            format!("Cannot drop column '{name}': needed in TTL config"),
        ));
    }
    // TiDB `checkIsDropColumnInForeignKey` (1828): a column that a local
    // foreign key references cannot be dropped.
    if let Some(fk) = info
        .foreign_keys
        .iter()
        .find(|fk| fk.cols.iter().any(|c| c.eq_ignore_ascii_case(name)))
    {
        return Err(Error::new(
            ERR_DEPENDENT_BY_FOREIGN_KEY,
            format!(
                "Cannot drop column '{name}': needed in a foreign key constraint '{}'",
                fk.name
            ),
        ));
    }
    // TiDB `checkIsDropColumnInReferencedTable` (1829): a column referenced by
    // a foreign key of any table (including a self-reference) cannot be
    // dropped either.
    for db in is.all_schemas() {
        let db_name = db.name.o().to_string();
        if !db_name.eq_ignore_ascii_case(&schema) {
            continue;
        }
        for child in is.schema_tables(&db_name) {
            for fk in &child.foreign_keys {
                if !fk.ref_table.eq_ignore_ascii_case(info.name.o()) {
                    continue;
                }
                let ref_cols = referenced_columns(fk, &info);
                if ref_cols.iter().any(|c| c.eq_ignore_ascii_case(name)) {
                    return Err(Error::new(
                        ERR_DEPENDENT_BY_REFERENCED_TABLE,
                        format!(
                            "Cannot drop column '{name}': needed in a foreign key constraint \
                             '{}' of table '{}'",
                            fk.name,
                            child.name.o()
                        ),
                    ));
                }
            }
        }
    }
    if info.indices.iter().any(|idx| {
        idx.columns
            .iter()
            .any(|c| c.name.o().eq_ignore_ascii_case(name))
    }) {
        // TiDB refuses to drop a column covered by a composite index or a
        // primary key (8200 message below); the indexes of a plain column are
        // dropped together with it.
        let covered_by_composite = info.indices.iter().any(|idx| {
            (idx.primary || idx.columns.len() > 1)
                && idx
                    .columns
                    .iter()
                    .any(|c| c.name.o().eq_ignore_ascii_case(name))
        });
        if covered_by_composite && !multi_spec {
            return Err(Error::new(
                8200,
                format!(
                    "can't drop column {name} with composite index covered or Primary Key covered now"
                ),
            ));
        }
        let mut covered: Vec<i64> = info
            .indices
            .iter()
            .filter(|idx| {
                idx.columns
                    .iter()
                    .any(|c| c.name.o().eq_ignore_ascii_case(name))
            })
            .map(|idx| idx.id)
            .collect();
        covered.sort_unstable();
        covered.dedup();
        for idx_id in &covered {
            drop_index_keys(storage, &info, *idx_id)?;
        }
        info.indices.retain(|idx| !covered.contains(&idx.id));
    }
    // TiDB `isDroppableColumn`: the only column of a table cannot be dropped.
    // A multi-spec ALTER checks the final column count as a whole instead.
    if !multi_spec && info.columns.len() == 1 {
        return Err(Error::new(
            ERR_CANT_REMOVE_ALL_FIELDS,
            format!("can't drop only column {name} in table {table}"),
        ));
    }
    // TiDB `checkVisibleColumnCnt(t, 0, 1)` for a single-spec DROP: when only
    // hidden (functional-index) columns would remain, the table is empty.
    let visible = info.columns.iter().filter(|c| !c.hidden).count();
    if !multi_spec && visible <= 1 {
        return Err(Error::new(
            ERR_TABLE_MUST_HAVE_COLUMNS,
            "A table must have at least 1 column",
        ));
    }
    info.columns.remove(pos);
    info.checks.retain(|check| !check_is_on_column(check, name));
    recompute_column_offsets(&mut info);
    meta.update_table(db.id, &info)?;
    meta.gen_schema_version()?;
    Ok(())
}

/// CHANGE / MODIFY / RENAME COLUMN: update the name and rewrite stored
/// values when the FieldType actually changes.
#[allow(clippy::too_many_arguments)]
/// Moving a column must not place a generated column before a column it
/// depends on, or leave a dependent generated column before it (3107).
fn validate_generated_order_after_move(
    info: &TableInfo,
    from: usize,
    position: &ColumnPosition,
) -> Result<()> {
    let mut names: Vec<String> = info
        .columns
        .iter()
        .map(|c| c.name.o().to_string())
        .collect();
    let moved = names.remove(from);
    let to = match position {
        ColumnPosition::First => 0,
        ColumnPosition::After(target) => names
            .iter()
            .position(|n| n.eq_ignore_ascii_case(target))
            .map(|i| i + 1)
            .unwrap_or(names.len()),
        ColumnPosition::None => names.len(),
    };
    let to = to.min(names.len());
    names.insert(to, moved);
    check_generated_order(&names, &info.columns)
}

/// Every generated column may only reference columns defined before it (3107).
pub(crate) fn check_generated_order(names: &[String], columns: &[ColumnInfo]) -> Result<()> {
    let position = |name: &str| names.iter().position(|n| n.eq_ignore_ascii_case(name));
    for col in columns {
        let Some(text) = col.generated_expr.as_deref() else {
            continue;
        };
        let Some(col_pos) = position(col.name.o()) else {
            continue;
        };
        let expr = sealdb_parser::sqlparser_bridge::lower::parse_expr(text)?;
        for (_table, dep) in expr.referenced_columns() {
            // Only references to *generated* columns defined later are refused;
            // a base column may appear after the generated one (admin.check).
            let dep_generated = columns
                .iter()
                .any(|c| c.name.o().eq_ignore_ascii_case(&dep) && c.generated_expr.is_some());
            if let Some(dep_pos) = position(&dep)
                && dep_pos > col_pos
                && dep_generated
            {
                return Err(Error::new(
                    ERR_COLUMN_WITH_GENERATED_DEPENDENCIES,
                    "Generated column can refer only to generated columns defined prior to it."
                        .to_string(),
                ));
            }
        }
    }
    Ok(())
}

/// TiDB `checkTypeChangeSupported` in `pkg/types/field_type.go`: the
/// conversions that are still unimplemented (and therefore report 8200).
fn check_type_change_supported(old_ft: &FieldType, new_ft: &FieldType) -> bool {
    use sealdb_types::field_type as ft;
    let time = |tp: u8| matches!(tp, ft::TYPE_DATE | ft::TYPE_DATETIME | ft::TYPE_TIMESTAMP);
    let stringy = |tp: u8| {
        matches!(
            tp,
            ft::TYPE_STRING
                | ft::TYPE_VARCHAR
                | ft::TYPE_VAR_STRING
                | ft::TYPE_BLOB
                | ft::TYPE_TINY_BLOB
                | ft::TYPE_MEDIUM_BLOB
                | ft::TYPE_LONG_BLOB
        )
    };
    let decimalish = |tp: u8| matches!(tp, ft::TYPE_NEW_DECIMAL | ft::TYPE_FLOAT | ft::TYPE_DOUBLE);
    let old = old_ft.tp;
    let new = new_ft.tp;
    // date/datetime/timestamp/time/year/string/json -> bit
    if (time(old)
        || old == ft::TYPE_DURATION
        || old == ft::TYPE_YEAR
        || stringy(old)
        || old == ft::TYPE_JSON)
        && new == ft::TYPE_BIT
    {
        return false;
    }
    // date/datetime/timestamp/time/year/decimal/float/double/json/bit -> enum/set
    if (time(old)
        || old == ft::TYPE_DURATION
        || old == ft::TYPE_YEAR
        || decimalish(old)
        || old == ft::TYPE_JSON
        || old == ft::TYPE_BIT)
        && matches!(new, ft::TYPE_ENUM | ft::TYPE_SET)
    {
        return false;
    }
    // enum/set/bit/decimal/float/double -> date/datetime/timestamp
    if (matches!(old, ft::TYPE_ENUM | ft::TYPE_SET | ft::TYPE_BIT) || decimalish(old)) && time(new)
    {
        return false;
    }
    // enum/set/bit -> time
    if matches!(old, ft::TYPE_ENUM | ft::TYPE_SET | ft::TYPE_BIT) && new == ft::TYPE_DURATION {
        return false;
    }
    true
}

#[allow(clippy::too_many_arguments)]
/// Subset of TiDB `types.CheckModifyTypeCompatible`'s reorg verdict: moving
/// across type classes, narrowing or re-signing an integer, or shortening a
/// string all rewrite the stored data.
fn modify_type_needs_reorg(old_ft: &FieldType, new_ft: &FieldType) -> bool {
    use sealdb_types::field_type as ft;
    let int_rank = |tp: u8| match tp {
        ft::TYPE_TINY => Some(1),
        ft::TYPE_SHORT => Some(2),
        ft::TYPE_INT24 => Some(3),
        ft::TYPE_LONG => Some(4),
        ft::TYPE_LONG_LONG => Some(5),
        _ => None,
    };
    let string_class =
        |tp: u8| matches!(tp, ft::TYPE_STRING | ft::TYPE_VARCHAR | ft::TYPE_VAR_STRING);
    match (int_rank(old_ft.tp), int_rank(new_ft.tp)) {
        (Some(a), Some(b)) => b < a || old_ft.is_unsigned() != new_ft.is_unsigned(),
        (Some(_), None) | (None, Some(_)) => true,
        (None, None) if string_class(old_ft.tp) && string_class(new_ft.tp) => {
            new_ft.flen >= 0 && old_ft.flen >= 0 && new_ft.flen < old_ft.flen
        }
        (None, None) => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn change_column(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &AlterTableStmt,
    old_name: &str,
    new_name: &str,
    type_name: Option<&str>,
    binary_literal_members: &[bool],
    default: Option<&sealdb_parser::ast::ColumnDefault>,
    generated: Option<&GeneratedColumn>,
    auto_random: Option<u32>,
    auto_random_range: Option<u32>,
    not_null: Option<bool>,
    charset: Option<&str>,
    collate: Option<&str>,
    comment: Option<&str>,
    zerofill: bool,
    binary_attr: bool,
    position: &ColumnPosition,
    current_db: &str,
    storage: &dyn Storage,
) -> Result<()> {
    validate_column_name(new_name)?;
    let (schema, table) = resolve_name(&stmt.table, current_db)?;
    let db = is
        .schema_by_name(&schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
    let mut info = is.table_by_name(&schema, &table).cloned().ok_or_else(|| {
        Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        )
    })?;
    let Some(pos) = info
        .columns
        .iter()
        .position(|c| c.name.o().eq_ignore_ascii_case(old_name))
    else {
        return Err(Error::new(
            ERR_BAD_FIELD,
            format!("Unknown column '{old_name}' in '{table}'"),
        ));
    };
    // TiDB `checkColumnInCheckConstraint`: a renamed column may not be used by
    // any CHECK constraint (3959).
    if !old_name.eq_ignore_ascii_case(new_name)
        && let Some(check) = info
            .checks
            .iter()
            .find(|check| check_uses_column(check, old_name))
    {
        return Err(check_column_dependency(&check.name, old_name));
    }
    if let Some(err) = partial_index_dependency(&info, old_name) {
        return Err(err);
    }
    if !old_name.eq_ignore_ascii_case(new_name)
        && info
            .columns
            .iter()
            .any(|c| c.name.o().eq_ignore_ascii_case(new_name))
    {
        return Err(Error::new(
            ERR_DUP_FIELDNAME,
            format!("Duplicate column name '{new_name}'"),
        ));
    }
    let mut new_ft = match type_name {
        Some(name) => field_type_from_name_with_binary(name, binary_literal_members)?,
        None => info.columns[pos].field_type.clone(),
    };
    match not_null {
        Some(true) => new_ft.flag |= sealdb_types::field_type::NOT_NULL_FLAG,
        Some(false) => new_ft.flag &= !sealdb_types::field_type::NOT_NULL_FLAG,
        None => {}
    }
    // TiDB `changeColumn`/`modifyColumn` force NOT NULL back on a PRIMARY KEY
    // column: the key constraint, not the re-specified type, owns the flag.
    if is_primary_key_column(&info, old_name) {
        new_ft.flag |= sealdb_types::field_type::NOT_NULL_FLAG;
    }
    if zerofill {
        new_ft.flag |= 64; // MySQL zerofillFlag
        new_ft.unsigned = true;
        new_ft.flag |= 32;
    }
    crate::create_table::check_column_attributes(new_name, &new_ft)?;
    crate::create_table::validate_enum_set_members(new_name, &new_ft)?;
    // TiDB `validateCommentLength` for the re-specified column comment (1629).
    let comment = crate::create_table::validate_comment_length(
        ERR_TOO_LONG_FIELD_COMMENT,
        "field",
        &new_name.to_lowercase(),
        comment,
        1024,
    )?;
    // TiDB `checkPriKeyConstraint`: an explicit `NULL` on a PRIMARY KEY
    // column is refused even when the column was already NOT NULL (1171).
    if not_null == Some(false) && is_primary_key_column(&info, old_name) {
        return Err(Error::new(
            ERR_PRIMARY_CANT_HAVE_NULL,
            "All parts of a PRIMARY KEY must be NOT NULL; if you need NULL in a key, \
             use UNIQUE instead"
                .to_string(),
        ));
    }
    // TiDB `ErrUnsupportedModifyCharset` (8200): only a fixed set of type
    // conversions is implemented yet (`checkTypeChangeSupported`).
    let old_ft = &info.columns[pos].field_type;
    if old_ft.tp != new_ft.tp && !check_type_change_supported(old_ft, &new_ft) {
        return Err(Error::new(
            ERR_UNSUPPORTED_MODIFY_CHARSET,
            format!(
                "Unsupported modify column: [ddl:8200]Unsupported modify column: change from original \
                 type {} to {} is currently unsupported yet",
                old_ft.type_name(),
                new_ft.type_name()
            ),
        ));
    }
    // TiDB `checkModifyTypes`: a change that needs a reorg is refused on a
    // PRIMARY KEY column (8200).
    if type_name.is_some()
        && is_primary_key_column(&info, old_name)
        && modify_type_needs_reorg(old_ft, &new_ft)
    {
        return Err(Error::new(
            ERR_UNSUPPORTED_DDL_OPERATION,
            "Unsupported modify column: this column has primary key flag",
        ));
    }
    // TiDB resolves the new definition's collation before the charset rules
    // below, so an unusable collation is 1273 even when the charset would also
    // change (8200).
    if let Some(collate) = collate
        && let Some(err) = sealdb_parser::charset::collation_validation_error(collate)
    {
        return Err(err);
    }
    // TiDB `checkModifyTypes` → `collate.CompatibleCollate` (8200): an indexed
    // column may not move to an incompatible collation, because the stored
    // index keys would have to be rewritten.
    if let Some(collate) = collate {
        let old_collate = info.columns[pos].field_type.collate.clone();
        if !compatible_collate(&old_collate, collate) && is_indexed_column(&info, old_name) {
            return Err(Error::new(
                ERR_UNSUPPORTED_MODIFY_CHARSET,
                format!(
                    "Unsupported modifying collation of column '{}' from '{}' to '{}' when index is defined on it.",
                    old_name.to_ascii_lowercase(),
                    old_collate,
                    collate.to_ascii_lowercase()
                ),
            ));
        }
    }
    // TiDB `checkAutoRandom` (8216): `AUTO_RANDOM(shard[, range])` may only be
    // added by converting a clustered integer AUTO_INCREMENT handle; the shard
    // bits may not shrink, the type must stay `bigint`, and the range bits are
    // fixed for the life of the column.
    let mut converted_from_auto_inc = false;
    {
        let col = &info.columns[pos];
        let old_is_pk = is_clustered_pk_column(&info, old_name);
        let old_shard = if old_is_pk {
            col.auto_random.unwrap_or(0)
        } else {
            0
        };
        let old_range = if old_is_pk {
            col.auto_random_range.unwrap_or(64)
        } else {
            0
        };
        let new_shard = auto_random.unwrap_or(0);
        let new_range = auto_random_range.unwrap_or(64);
        if old_shard != new_shard {
            if old_shard < new_shard {
                if old_shard == 0 {
                    let conv = col.auto_increment && is_pk_handle_column(&info, col);
                    if !conv {
                        return Err(Error::new(
                            ERR_INVALID_AUTO_RANDOM,
                            "Invalid auto random: auto_random can only be converted from auto_increment clustered primary key",
                        ));
                    }
                    converted_from_auto_inc = true;
                }
                if new_shard > 15 {
                    return Err(Error::new(
                        ERR_INVALID_AUTO_RANDOM,
                        format!(
                            "Invalid auto random: max allowed auto_random shard bits is 15, but got {new_shard} on column `{old_name}`"
                        ),
                    ));
                }
            } else if new_shard == 0 {
                return Err(Error::new(
                    ERR_INVALID_AUTO_RANDOM,
                    "Invalid auto random: adding/dropping/modifying auto_random is not supported",
                ));
            } else {
                return Err(Error::new(
                    ERR_INVALID_AUTO_RANDOM,
                    "Invalid auto random: decreasing auto_random shard bits is not supported",
                ));
            }
        }
        if old_shard > 0 || new_shard > 0 {
            if col.field_type.tp != new_ft.tp {
                return Err(Error::new(
                    ERR_INVALID_AUTO_RANDOM,
                    "Invalid auto random: modifying the auto_random column type is not supported",
                ));
            }
            if new_ft.tp != TYPE_LONG_LONG {
                return Err(Error::new(
                    ERR_INVALID_AUTO_RANDOM,
                    format!(
                        "Invalid auto random: auto_random option must be defined on `bigint` column, but not on `{}` column",
                        new_ft.type_name()
                    ),
                ));
            }
            if default.is_some() {
                return Err(Error::new(
                    ERR_INVALID_AUTO_RANDOM,
                    "Invalid auto random: auto_random is incompatible with default",
                ));
            }
        }
        let range_or_default = |bits: u32| if bits == 0 { 64 } else { bits };
        if range_or_default(old_range) != range_or_default(new_range) {
            return Err(Error::new(
                ERR_INVALID_AUTO_RANDOM,
                "Invalid auto random: alter the range bits of auto_random column is not supported",
            ));
        }
        if converted_from_auto_inc {
            // TiDB `checkNewAutoRandomBits`: the next incremental value must
            // still fit in the bits left after the shard (and sign) bits.
            let next = u64::try_from(meta.peek_auto_id(info.id).saturating_add(1).max(1))
                .unwrap_or(u64::MAX);
            let used_bits = 64 - next.leading_zeros() as u64;
            let inc_bits = (new_range.saturating_sub(new_shard) as u64)
                .saturating_sub(if new_ft.unsigned { 0 } else { 1 });
            if used_bits > inc_bits {
                let overflow = used_bits - inc_bits;
                return Err(Error::new(
                    ERR_INVALID_AUTO_RANDOM,
                    format!(
                        "Invalid auto random: max allowed auto_random shard bits is {}, but got {new_shard} on column `{old_name}`",
                        new_shard.saturating_sub(overflow as u32)
                    ),
                ));
            }
        }
        if auto_random.is_some() {
            crate::create_table::validate_auto_random_bits(
                auto_random,
                auto_random_range,
                &new_ft,
            )?;
        }
    }
    if converted_from_auto_inc {
        // TiDB `checkNewAutoRandomBits` → `applyNewAutoRandomBits`: reserve one
        // auto-increment value (so concurrent DML cannot reuse it) and rebase
        // the AUTO_RANDOM allocator behind it.
        let next = meta.peek_auto_id(info.id).saturating_add(1).max(1);
        meta.bump_auto_id(info.id, next)?;
        meta.set_auto_random(info.id, i64::try_from(next).unwrap_or(i64::MAX));
    }
    // TiDB `checkModifyCharsetAndCollation` (8200): only utf8/latin1 moving to
    // utf8mb4 (or the same charset) is supported; every other charset change
    // is refused.
    let old_charset = info.columns[pos].field_type.charset.clone();
    if let Some(charset) = charset
        && !charset.eq_ignore_ascii_case(&old_charset)
    {
        let normalized = |name: &str| {
            if name.eq_ignore_ascii_case("utf8mb3") {
                "utf8".to_string()
            } else {
                name.to_ascii_lowercase()
            }
        };
        let from = normalized(&old_charset);
        let to = normalized(charset);
        let supported = (from == "utf8" && to == "utf8mb4")
            || (from == "utf8" && to == "utf8")
            || (from == "utf8mb4" && to == "utf8mb4")
            || (from == "latin1" && to == "utf8mb4");
        if !supported {
            return Err(Error::new(
                ERR_UNSUPPORTED_MODIFY_CHARSET,
                format!("Unsupported modify charset from {old_charset} to {charset}"),
            ));
        }
    }
    if let Some(charset) = charset {
        new_ft.charset = charset.to_string();
    }
    if let Some(collate) = collate {
        new_ft.collate = collate.to_string();
    }
    // TiDB `OverwriteCollationWithBinaryFlag` for `MODIFY`/`CHANGE`.
    if binary_attr && !(charset.is_some() && collate.is_some()) && new_ft.is_character_type() {
        let charset = new_ft.charset.clone();
        new_ft.collate = sealdb_parser::charset::Collation::default_for_charset(&charset).name;
    }
    // TiDB `decodeEnumSetBinaryLiteralToUTF8` for `MODIFY COLUMN`.
    crate::create_table::decode_enum_set_binary_literals(&mut new_ft);
    if let Some(name) = type_name {
        crate::create_table::adjust_lob_tier(&mut new_ft, name);
    }
    // TiDB `getModifiableColumnJob` → `checkColumnFieldLength`: the new type is
    // checked against the 65535-byte row limit after its charset is resolved.
    crate::create_table::check_varchar_max_length(new_name, &mut new_ft)?;
    let renaming = !old_name.eq_ignore_ascii_case(new_name);
    if renaming && used_by_partition_function(&info, old_name) {
        return Err(partition_column_dependency(old_name));
    }
    if renaming && has_dependent_expression_index(&info, old_name) {
        return Err(expression_index_dependency(old_name));
    }
    if renaming && has_dependent_generated_column(&info, old_name) {
        return Err(generated_column_dependency(old_name));
    }
    if info
        .ttl
        .as_ref()
        .is_some_and(|ttl| ttl_column_name(&ttl.expr).eq_ignore_ascii_case(old_name))
    {
        if !is_temporal_type(new_ft.tp) {
            return Err(Error::new(
                ERR_TTL_INVALID_COLUMN,
                format!(
                    "Field '{new_name}' is of a not supported type for TTL config, \
                     expect DATETIME, DATE or TIMESTAMP"
                ),
            ));
        }
        if !old_name.eq_ignore_ascii_case(new_name)
            && let Some(ttl) = info.ttl.as_mut()
        {
            ttl.expr = ttl
                .expr
                .replace(&format!("`{old_name}`"), &format!("`{new_name}`"));
        }
    }
    if info.pk_is_handle
        && info
            .handle_column()
            .is_some_and(|handle| handle.id == info.columns[pos].id)
        && new_ft.eval_type() != EvalType::Int
    {
        return Err(Error::unsupported("MODIFY handle column type"));
    }
    let changed = field_type_changed(&info.columns[pos].field_type, &new_ft);
    // TiDB `getModifiableColumnJob` refuses most reshapes of a generated
    // column with 3106 and a reason-specific message.
    let old_generated = info.columns[pos].generated_expr.is_some();
    let old_stored = info.columns[pos].generated_stored;
    // MODIFY / CHANGE always re-specify the type, so a missing `AS (...)` means
    // the column becomes a plain one; RENAME COLUMN leaves it untouched.
    let respecifies_column = type_name.is_some();
    let mut generated_expr_changed = false;
    if old_generated && respecifies_column {
        match generated {
            None => {
                // Turning a stored generated column plain is allowed (the
                // materialised values are kept); a virtual one is not.
                if !old_stored {
                    return Err(unsupported_generated("Changing the STORED status"));
                }
            }
            Some(new_generated) => {
                if new_generated.stored != old_stored {
                    return Err(unsupported_generated("Changing the STORED status"));
                }
                let old_expr = info.columns[pos]
                    .generated_expr
                    .as_deref()
                    .unwrap_or_default();
                let expr_changed = !same_generated_expr(old_expr, &new_generated.expr);
                if expr_changed && old_stored {
                    return Err(unsupported_generated("modifying a stored column"));
                }
                if expr_changed && is_indexed_column(&info, old_name) {
                    return Err(unsupported_generated("modifying an indexed column"));
                }
                generated_expr_changed = expr_changed;
            }
        }
    } else if !old_generated && generated.is_some_and(|g| g.stored) {
        return Err(unsupported_generated("modifying a stored column"));
    }
    // TiDB `checkModifyColumnWithForeignKeyConstraint`: runs for every MODIFY,
    // even when the type only grows (a DECIMAL flen/scale change is refused).
    check_foreign_key_column_change(is, &schema, &info, &info.columns[pos], new_name, &new_ft)?;
    if changed {
        // A BLOB/TEXT target cannot carry a full-column index key (1170).
        check_blob_index_length(&info, old_name, &new_ft, new_name)?;
    }
    if changed && has_dependent_generated_column(&info, old_name) {
        // TiDB runs the MODIFY, hits the 3108 dependency check and reports it
        // wrapped in 3106 (`[ddl:3108]` keeps the inner error's code).
        return Err(Error::new(
            ERR_UNSUPPORTED_ON_GENERATED_COLUMN,
            format!(
                "'[ddl:3108]Column '{old_name}' has a generated column dependency.' is not supported for generated columns."
            ),
        ));
    }
    // TiDB `getModifiableColumnJob` builds the new column from the spec alone
    // (`DefaultValue` stays nil unless the statement spells DEFAULT), so a
    // MODIFY/CHANGE that omits DEFAULT drops the old default instead of
    // revalidating it against the new type.
    // A sequence default is an integer-only expression evaluated per row; its
    // text is not a literal, so the literal checks below are skipped (8228 for
    // a non-integer column type).
    let sequence_default =
        default.is_some_and(|default| crate::create_table::is_sequence_default_expr(&default.text));
    if sequence_default {
        crate::create_table::validate_sequence_default_type(new_name, &new_ft)?;
    }
    // A function-call default keeps its body (see `add_column`).
    let expr_default = default
        .filter(|default| default.is_expr)
        .map(|default| default.text.clone());
    let raw_default = default.map(|default| default.text.as_str());
    let effective_default = match (&expr_default, raw_default) {
        (Some(text), _) => Some(text.clone()),
        (None, Some(default)) => crate::create_table::normalize_lob_default(
            new_name,
            &new_ft,
            Some(normalize_default(&new_ft, default)),
        )?,
        (None, None) => None,
    };
    validate_display_width(new_name, &new_ft)?;
    if !sequence_default && expr_default.is_none() {
        validate_default_literal(new_name, &new_ft, effective_default.as_deref())?;
        validate_default_fsp(new_name, &new_ft, effective_default.as_deref())?;
    }
    info.columns[pos].default_is_expr = expr_default.is_some();
    match effective_default {
        Some(default) => {
            info.columns[pos].origin_default_expr =
                crate::create_table::origin_default_for(&new_ft, &default);
            info.columns[pos].default_expr = Some(default);
        }
        None if respecifies_column => {
            info.columns[pos].default_expr = None;
            info.columns[pos].origin_default_expr = None;
        }
        None => {}
    }
    if generated.is_some() || respecifies_column {
        match generated {
            Some(generated) => {
                validate_generated_expr(new_name, &generated.expr)?;
                info.columns[pos].generated_expr = Some(generated.expr.clone());
                info.columns[pos].generated_stored = generated.stored;
                validate_generated_auto_increment(&info.columns, Some(new_name))?;
                validate_generated_column_refs(&info.columns, Some(new_name))?;
                // A rewritten expression may only look backwards in the
                // column list (3107).
                let names: Vec<String> = info
                    .columns
                    .iter()
                    .map(|c| c.name.o().to_string())
                    .collect();
                check_generated_order(&names, &info.columns)?;
            }
            None => {
                info.columns[pos].generated_expr = None;
                info.columns[pos].generated_stored = false;
            }
        }
    }
    // A freshly added NOT NULL needs a reorg just like a type change: TiDB
    // fails the job on the first NULL it meets (1265).
    let not_null_added = new_ft.flag & sealdb_types::field_type::NOT_NULL_FLAG != 0
        && info.columns[pos].field_type.flag & sealdb_types::field_type::NOT_NULL_FLAG == 0;
    if changed || not_null_added {
        // A single-spec CHANGE runs the reorg under the new column name; a
        // multi-schema change splits into MODIFY (old name) + RENAME, so its
        // truncation error keeps the original name.
        let multi_spec = stmt.specs.len() > 1;
        let old_name = info.columns[pos].name.o().to_string();
        let convert_name = if multi_spec {
            old_name.as_str()
        } else {
            new_name
        };
        rewrite_column_rows(
            storage,
            &info,
            info.columns[pos].id,
            convert_name,
            new_name,
            &new_ft,
        )?;
    }
    let previous = info.columns[pos].name.o().to_string();
    info.columns[pos].name = CIStr::new(new_name);
    info.columns[pos].field_type = new_ft;
    if let Some(shard) = auto_random {
        let previous_range = info.columns[pos].auto_random_range;
        info.columns[pos].auto_random = Some(shard);
        info.columns[pos].auto_random_range = auto_random_range.or(previous_range).or(Some(64));
        // An AUTO_RANDOM column allocates through the shard-bit allocator, so
        // it never keeps AUTO_INCREMENT (TiDB `applyNewAutoRandomBits`).
        info.columns[pos].auto_increment = false;
    }
    if let Some(comment) = comment {
        info.columns[pos].comment = Some(comment.to_string());
    }
    if generated_expr_changed {
        recompute_generated_rows(storage, &info)?;
    }
    for idx in &mut info.indices {
        for ic in &mut idx.columns {
            if ic.name.o().eq_ignore_ascii_case(&previous) {
                ic.name = CIStr::new(new_name);
            }
        }
    }
    // A FOREIGN KEY follows its column through a rename (TiDB rebuilds the
    // constraint with the new name).
    for fk in &mut info.foreign_keys {
        for col in &mut fk.cols {
            if col.eq_ignore_ascii_case(&previous) {
                *col = new_name.to_string();
            }
        }
    }
    // TiDB re-runs `buildIndexColumns`: widening an indexed column past the
    // 3072-byte key limit is 1071.
    crate::expr_index::revalidate_index_lengths(&info)?;
    if changed {
        let affected: Vec<i64> = info
            .indices
            .iter()
            .filter(|idx| {
                idx.columns
                    .iter()
                    .any(|c| c.name.o().eq_ignore_ascii_case(new_name))
            })
            .map(|idx| idx.id)
            .collect();
        for (n, idx_id) in affected.into_iter().enumerate() {
            drop_index_keys(storage, &info, idx_id)?;
            if let Some(mut idx) = info.indices.iter().find(|idx| idx.id == idx_id).cloned() {
                // TiDB rebuilds a reorged index under a temporary name
                // (`_Idx$_<name>_<n>`); a duplicate entry found while
                // rebuilding is reported against that name.
                idx.name = CIStr::new(format!("_Idx$_{}_{n}", idx.name.o()));
                backfill_index(storage, &info, &idx)?;
            }
        }
    }
    if needs_column_move(position, new_name) {
        validate_generated_order_after_move(&info, pos, position)?;
        let col = info.columns.remove(pos);
        let insert_at = column_insert_index(&info, position)?;
        info.columns.insert(insert_at, col);
        recompute_column_offsets(&mut info);
    }
    // The rebuild re-evaluates literal defaults for the whole table.
    for col in &mut info.columns {
        if let Some(default) = col.default_expr.clone() {
            col.default_expr = Some(requote_default(&col.field_type, &default));
        }
    }
    check_invisible_primary_key(&info)?;
    meta.update_table(db.id, &info)?;
    meta.gen_schema_version()?;
    Ok(())
}

fn field_type_changed(old: &FieldType, new: &FieldType) -> bool {
    old.tp != new.tp
        || old.unsigned != new.unsigned
        || old.decimal != new.decimal
        || (new.flen >= 0 && old.flen >= 0 && new.flen < old.flen)
        || (matches!(new.tp, TYPE_ENUM | TYPE_SET) && old.elems != new.elems)
}

fn rewrite_column_rows(
    storage: &dyn Storage,
    info: &TableInfo,
    col_id: i64,
    col_name: &str,
    null_error_name: &str,
    new_ft: &FieldType,
) -> Result<()> {
    let old_types = info.col_field_types();
    let mut txn = storage.begin()?;
    let mut reorg_warnings: Vec<(i32, String)> = Vec::new();
    let mut row_no = 0usize;
    for physical_id in info.physical_ids() {
        let start = gen_table_record_prefix(physical_id);
        let end = next_prefix(start.as_bytes());
        let pairs = txn.scan(start.as_bytes(), &end)?;
        for (key, raw) in pairs {
            row_no += 1;
            let decoded = decode_row(&raw, &old_types);
            let mut col_ids = Vec::with_capacity(info.columns.len());
            let mut values = Vec::with_capacity(info.columns.len());
            for col in &info.columns {
                let mut value = decoded
                    .iter()
                    .find(|(id, _)| *id == col.id)
                    .map(|(_, v)| v.clone())
                    .unwrap_or(sealdb_types::Datum::Null);
                if col.id == col_id {
                    // TiDB substitutes `CURRENT_TIMESTAMP` when a NULL from a
                    // non-TIMESTAMP column reaches a NOT NULL TIMESTAMP column;
                    // its later null scan skips this shape entirely.
                    if value.is_null()
                        && new_ft.flag & sealdb_types::field_type::NOT_NULL_FLAG != 0
                        && new_ft.tp == sealdb_types::field_type::TYPE_TIMESTAMP
                        && col.field_type.tp != sealdb_types::field_type::TYPE_TIMESTAMP
                    {
                        value = sealdb_types::Datum::Time(current_timestamp_value(new_ft)?);
                    }
                    // A NULL left in a column that just became NOT NULL aborts
                    // the reorg job (TiDB reports 1265 for the first row).
                    if new_ft.flag & sealdb_types::field_type::NOT_NULL_FLAG != 0 && value.is_null()
                    {
                        return Err(Error::new(
                            sealdb_errno::ERR_WARN_DATA_TRUNCATED,
                            format!(
                                "Data truncated for column '{null_error_name}' at row {row_no}"
                            ),
                        ));
                    }
                    value = convert_column_value(
                        &value,
                        &col.field_type,
                        new_ft,
                        col_name,
                        &mut reorg_warnings,
                    )?;
                }
                col_ids.push(col.id);
                values.push(value);
            }
            txn.set(&key, &encode_row(&col_ids, &values))?;
        }
    }
    txn.commit()?;
    push_reorg_warnings(&reorg_warnings);
    Ok(())
}

/// TiDB collects reorg warnings per error code and hands them to the statement
/// once the job finishes: one occurrence is reported verbatim, several collapse
/// into `<n> warnings with this error code, first warning: <first>`.
fn push_reorg_warnings(warnings: &[(i32, String)]) {
    let mut order: Vec<i32> = Vec::new();
    let mut counts: std::collections::HashMap<i32, (usize, &str)> =
        std::collections::HashMap::new();
    for (code, message) in warnings {
        let entry = counts.entry(*code).or_insert_with(|| {
            order.push(*code);
            (0, message.as_str())
        });
        entry.0 += 1;
    }
    for code in order {
        let (count, first) = counts[&code];
        let message = if count == 1 {
            first.to_string()
        } else {
            format!("{count} warnings with this error code, first warning: {first}")
        };
        sealdb_expression::note_warning(code, message);
    }
}

/// Integer bounds enforced when a `MODIFY`/`CHANGE` narrows the column type.
fn integer_bounds(ft: &FieldType) -> Option<(i128, i128)> {
    let (min, max) = match ft.tp {
        sealdb_types::field_type::TYPE_TINY => (-128i128, 127i128),
        sealdb_types::field_type::TYPE_SHORT => (-32_768, 32_767),
        sealdb_types::field_type::TYPE_INT24 => (-8_388_608, 8_388_607),
        sealdb_types::field_type::TYPE_LONG => {
            (i64::from(i32::MIN) as i128, i64::from(i32::MAX) as i128)
        }
        sealdb_types::field_type::TYPE_LONG_LONG => (i64::MIN as i128, i64::MAX as i128),
        _ => return None,
    };
    if ft.is_unsigned() {
        Some((0, max * 2 + 1))
    } else {
        Some((min, max))
    }
}

fn convert_column_value(
    value: &sealdb_types::Datum,
    old_ft: &FieldType,
    ft: &FieldType,
    col_name: &str,
    reorg_warnings: &mut Vec<(i32, String)>,
) -> Result<sealdb_types::Datum> {
    // An ENUM row stores the member ordinal; the invalid ordinal 0 (written by
    // non-strict inserts of an unknown/empty label) stays 0 across a reorg
    // instead of being re-mapped through its empty label text.
    if old_ft.tp == sealdb_types::field_type::TYPE_ENUM
        && ft.tp == sealdb_types::field_type::TYPE_ENUM
        && let sealdb_types::Datum::Enum(enum_value) = value
        && enum_value.number == 0
    {
        return Ok(sealdb_types::Datum::Enum(sealdb_types::EnumValue {
            label: Vec::new(),
            number: 0,
        }));
    }
    // Re-check ENUM/SET member labels when a reorg narrows or reorders the
    // member list: an existing value that is no longer a valid member fails
    // with 1265 in strict mode (and warns outside strict mode).
    if matches!(ft.tp, TYPE_ENUM | TYPE_SET)
        && matches!(old_ft.tp, TYPE_ENUM | TYPE_SET)
        && let sealdb_types::Datum::Enum(enum_value) = value
    {
        let label_text = String::from_utf8_lossy(&enum_value.label).into_owned();
        let elems = ft.elems.as_deref().unwrap_or_default();
        let valid = if ft.tp == TYPE_ENUM {
            if label_text.is_empty() {
                elems.iter().any(|m| m.is_empty())
            } else {
                ft.enum_set_number(&enum_value.label) != 0
            }
        } else if label_text.is_empty() {
            true
        } else {
            label_text
                .split(',')
                .all(|part| elems.iter().any(|m| m.eq_ignore_ascii_case(part)))
        };
        if !valid {
            let msg = format!(
                "Data truncated for column '{col_name}', value is '{}'",
                datum_text(value)
            );
            if strict_sql_mode() {
                return Err(Error::new(sealdb_errno::ERR_WARN_DATA_TRUNCATED, msg));
            }
            reorg_warnings.push((sealdb_errno::ERR_WARN_DATA_TRUNCATED, msg));
            if ft.tp == TYPE_ENUM {
                return Ok(sealdb_types::Datum::Enum(sealdb_types::EnumValue {
                    label: Vec::new(),
                    number: 0,
                }));
            }
            let mut bits = 0u64;
            for part in label_text.split(',') {
                if let Some(i) = elems.iter().position(|m| m.eq_ignore_ascii_case(part)) {
                    bits |= 1u64 << i;
                }
            }
            return Ok(sealdb_types::Datum::Enum(sealdb_types::EnumValue {
                label: ft.enum_set_label(bits),
                number: bits,
            }));
        }
    }
    // A JSON source contributes its scalar form: a string is unquoted and a
    // number keeps its text (a boolean/object/array/`null` keeps the raw text
    // so the target's own error reports it).
    let json_temporal;
    let value = if old_ft.tp == sealdb_types::field_type::TYPE_JSON
        && ft.eval_type() == EvalType::Datetime
        && let sealdb_types::Datum::Bytes(bytes) = value
    {
        json_temporal = json_temporal_source(bytes, ft)?;
        &json_temporal
    } else {
        value
    };
    // TiDB's reorg row decoder shifts a TIMESTAMP column's UTC value into the
    // session zone before converting it to any other type.
    let localized_timestamp;
    let value = if old_ft.tp == sealdb_types::field_type::TYPE_TIMESTAMP
        && ft.tp != sealdb_types::field_type::TYPE_TIMESTAMP
        && let sealdb_types::Datum::Time(t) = value
        && t.year != 0
    {
        localized_timestamp =
            sealdb_types::Datum::Time(sealdb_expression::utc_to_session_local(*t)?);
        &localized_timestamp
    } else {
        value
    };
    // ENUM/SET and BIT sources convert to a numeric target by value (member
    // index / bitmask / big-endian bits), not by their text form; a JSON source
    // contributes its scalar value (`true` → 1, a string its unquoted text).
    let numeric_source;
    let json_source;
    let value = if matches!(
        ft.eval_type(),
        EvalType::Int | EvalType::Real | EvalType::Decimal
    ) {
        match value {
            sealdb_types::Datum::Enum(e) => {
                numeric_source = sealdb_types::Datum::I64(e.number as i64);
                &numeric_source
            }
            sealdb_types::Datum::Bit(bytes) => {
                numeric_source = sealdb_types::Datum::U64(
                    bytes.iter().fold(0u64, |acc, b| (acc << 8) | u64::from(*b)),
                );
                &numeric_source
            }
            sealdb_types::Datum::Bytes(bytes)
                if old_ft.tp == sealdb_types::field_type::TYPE_JSON
                    && ft.eval_type() != EvalType::Int =>
            {
                json_source = json_numeric_source(bytes, ft)?;
                &json_source
            }
            other => other,
        }
    } else {
        value
    };
    // A BIT value cast to JSON becomes a JSON string of its raw bytes
    // (`b'10101'` → `"\u0015"`).
    if ft.tp == sealdb_types::field_type::TYPE_JSON
        && let sealdb_types::Datum::Bit(bytes) = value
    {
        let text = String::from_utf8_lossy(bytes).into_owned();
        let json = serde_json::to_string(&text).unwrap_or_else(|_| "\"\"".to_string());
        return Ok(sealdb_types::Datum::Bytes(json.into_bytes()));
    }
    // A numeric value cast to JSON keeps full DOUBLE precision (a FLOAT column
    // prints its float64 expansion) and drops DECIMAL scale padding.
    if ft.tp == sealdb_types::field_type::TYPE_JSON {
        let text = match value {
            sealdb_types::Datum::F64(v) => Some(sealdb_types::shortest_f64(*v)),
            sealdb_types::Datum::Decimal(d) => Some(trim_decimal_zeros(&d.to_string())),
            // TiDB `Datum.convertToMysqlJSON`: a temporal value becomes a JSON
            // *string* of its display form (`"2020-10-30 08:21:33.455555"`),
            // always with six fractional digits.
            sealdb_types::Datum::Time(t) => {
                Some(serde_json::to_string(&json_temporal_text(t)).unwrap_or_default())
            }
            _ => None,
        };
        if let Some(text) = text {
            return Ok(sealdb_types::Datum::Bytes(text.into_bytes()));
        }
    }
    // Narrowing an integer column to ENUM/SET reinterprets the number as a
    // member index (ENUM) / bitmask (SET); a number outside the member range
    // truncates the value: 1265 in strict mode, a warning otherwise.
    if matches!(ft.tp, TYPE_ENUM | TYPE_SET)
        && let Some(n) = integer_datum(value)
    {
        let members = ft.elems.as_ref().map(|e| e.len()).unwrap_or(0);
        let in_range = n >= 0
            && match ft.tp {
                TYPE_ENUM => (n as u128) <= members as u128,
                _ => members >= 63 || (n as u128) < (1u128 << members),
            };
        let text = datum_text(value);
        let truncated = format!("Data truncated for column '{col_name}', value is '{text}'");
        if !in_range {
            if strict_sql_mode() {
                return Err(Error::new(sealdb_errno::ERR_WARN_DATA_TRUNCATED, truncated));
            }
            reorg_warnings.push((sealdb_errno::ERR_WARN_DATA_TRUNCATED, truncated));
            return Ok(sealdb_types::Datum::Enum(sealdb_types::EnumValue {
                label: Vec::new(),
                number: 0,
            }));
        }
        let elems = ft.elems.as_deref().unwrap_or_default();
        let label = if ft.tp == TYPE_ENUM {
            if n == 0 {
                String::new()
            } else {
                elems.get((n - 1) as usize).cloned().unwrap_or_default()
            }
        } else {
            let mut parts = Vec::new();
            for (i, elem) in elems.iter().enumerate() {
                if n as u128 & (1u128 << i) != 0 {
                    parts.push(elem.as_str());
                }
            }
            parts.join(",")
        };
        return Ok(sealdb_types::Datum::Enum(sealdb_types::EnumValue {
            label: label.into_bytes(),
            number: n as u64,
        }));
    }
    // A numeric zero read as a date/datetime: strict mode reports 1292, while a
    // non-strict reorg stores the zero temporal value (TiDB treats the
    // `NO_ZERO_DATE` / `NO_ZERO_IN_DATE` pair as advisory outside strict mode).
    if matches!(
        ft.tp,
        sealdb_types::field_type::TYPE_DATE
            | sealdb_types::field_type::TYPE_DATETIME
            | sealdb_types::field_type::TYPE_TIMESTAMP
    ) && zero_number(value)
    {
        let kind = match ft.tp {
            sealdb_types::field_type::TYPE_DATE => "date",
            sealdb_types::field_type::TYPE_TIMESTAMP => "timestamp",
            _ => "datetime",
        };
        let msg = format!("Incorrect {kind} value: '{}'", datum_text(value));
        if strict_sql_mode() {
            return Err(Error::new(sealdb_errno::ERR_TRUNCATED_WRONG_VALUE, msg));
        }
        reorg_warnings.push((sealdb_errno::ERR_TRUNCATED_WRONG_VALUE, msg));
        return Ok(zero_temporal(ft));
    }
    // TIMESTAMP only holds 1970-01-01 00:00:01 .. 2038-01-19 03:14:07 UTC
    // (TiDB converts the stored wall clock through the session zone first).
    if ft.tp == sealdb_types::field_type::TYPE_TIMESTAMP
        && let sealdb_types::Datum::Time(t) = value
    {
        let utc = sealdb_expression::session_local_to_utc(*t).unwrap_or(*t);
        let stamp = (
            utc.year, utc.month, utc.day, utc.hour, utc.minute, utc.second,
        );
        if stamp <= (1970, 1, 1, 0, 0, 0) || stamp > (2038, 1, 19, 3, 14, 7) {
            let msg = format!("Incorrect timestamp value: '{}'", t);
            // Outside strict mode an out-of-range TIMESTAMP becomes the zero
            // timestamp with a warning instead of failing the reorg.
            if !strict_sql_mode() {
                reorg_warnings.push((sealdb_errno::ERR_TRUNCATED_WRONG_VALUE, msg));
                return Ok(zero_temporal(ft));
            }
            return Err(Error::new(sealdb_errno::ERR_TRUNCATED_WRONG_VALUE, msg));
        }
    }
    // Converting a string column to JSON validates every value (TiDB
    // `ParseBinaryJSONFromString`, 3140).
    if ft.tp == sealdb_types::field_type::TYPE_JSON
        && let Some(bytes) = match value {
            sealdb_types::Datum::Bytes(bytes) | sealdb_types::Datum::Bit(bytes) => {
                Some(bytes.as_slice())
            }
            sealdb_types::Datum::Enum(e) => Some(e.label.as_slice()),
            _ => None,
        }
    {
        let reason = if bytes.is_empty() {
            Some("The document is empty")
        } else if serde_json::from_slice::<serde_json::Value>(bytes).is_err() {
            Some("The document root must not be followed by other values.")
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(Error::new(
                sealdb_errno::ERR_INVALID_JSON_TEXT,
                format!("Invalid JSON text: {reason}"),
            ));
        }
    }
    // A value wider than `BINARY(N)` truncates: 1265 in strict mode, a warning
    // otherwise (TiDB reports the reorg, not the INSERT 1406).
    if ft.tp == sealdb_types::field_type::TYPE_STRING && ft.charset == "binary" && ft.flen > 0 {
        let bytes = value.as_bytes();
        if bytes.len() > ft.flen as usize {
            let msg = format!(
                "Data truncated for column '{col_name}', value is '{}'",
                datum_text(value)
            );
            if strict_sql_mode() {
                return Err(Error::new(sealdb_errno::ERR_WARN_DATA_TRUNCATED, msg));
            }
            reorg_warnings.push((sealdb_errno::ERR_WARN_DATA_TRUNCATED, msg));
        }
    }
    // A character column narrowed below the stored text fails the reorg with
    // 1265 in strict mode; outside strict mode TiDB truncates the value (with a
    // warning), which the length clamp at the end of this function applies.
    if ft.tp == sealdb_types::field_type::TYPE_STRING
        && ft.charset != "binary"
        && ft.flen > 0
        && String::from_utf8_lossy(&value.as_bytes()).chars().count() > ft.flen as usize
    {
        let msg = format!(
            "Data truncated for column '{col_name}', value is '{}'",
            datum_text(value)
        );
        if strict_sql_mode() {
            return Err(Error::new(sealdb_errno::ERR_WARN_DATA_TRUNCATED, msg));
        }
        reorg_warnings.push((sealdb_errno::ERR_WARN_DATA_TRUNCATED, msg));
    }
    // A decimal target that cannot hold the source's integer digits reports
    // TiDB `ErrDataOutOfRange` (1690) `DECIMAL value is out of range in '(M, D)'`.
    let decimal_target = matches!(
        ft.tp,
        sealdb_types::field_type::TYPE_NEW_DECIMAL | sealdb_types::field_type::TYPE_DECIMAL
    );
    if decimal_target
        && ft.flen > 0
        && let Some(digits) = integer_digit_count(value)
    {
        let scale = ft.decimal.max(0) as i64;
        let allowed = (i64::from(ft.flen) - scale).max(0) as u32;
        if digits > allowed {
            let msg = format!(
                "DECIMAL value is out of range in '({}, {})'",
                ft.flen,
                ft.decimal.max(0)
            );
            if strict_sql_mode() {
                return Err(Error::new(sealdb_errno::ERR_DATA_OUT_OF_RANGE, msg));
            }
            reorg_warnings.push((sealdb_errno::ERR_DATA_OUT_OF_RANGE, msg));
            let mut max = "9".repeat(allowed as usize);
            if scale > 0 {
                max.push('.');
                max.push_str(&"9".repeat(scale as usize));
            }
            return Ok(sealdb_types::Datum::Decimal(
                sealdb_types::mydecimal::MyDecimal::parse(&max).map_err(|err| {
                    Error::new(sealdb_errno::ERR_DATA_OUT_OF_RANGE, err.to_string())
                })?,
            ));
        }
    }
    // A DECIMAL value with more fractional digits than the target scale is
    // rounded, and TiDB reports `Truncated incorrect DECIMAL value` (1292) per
    // rounded value — a warning even in strict mode.
    if decimal_target
        && ft.decimal >= 0
        && let Some((text, scale)) = decimal_source_scale(value)
        && scale > ft.decimal.max(0) as usize
        && text
            .split_once('.')
            .map(|(_, frac)| {
                frac[ft.decimal.max(0) as usize..]
                    .bytes()
                    .any(|b| b != b'0')
            })
            .unwrap_or(false)
    {
        reorg_warnings.push((
            sealdb_errno::ERR_TRUNCATED_WRONG_VALUE,
            format!("Truncated incorrect DECIMAL value: '{text}'"),
        ));
    }
    // YEAR keeps the 2-digit mapping (1-69 → 20xx, 70-99 → 19xx) after
    // rounding the source; anything else must be 0 or 1901-2155 (1264).
    if ft.tp == sealdb_types::field_type::TYPE_YEAR
        && let Some(n) = year_source_value(value, old_ft.tp)
    {
        return year_column_value(n, col_name, datum_text(value), reorg_warnings);
    }
    // DECIMAL rejects a BINARY(N) value byte for byte (the NUL padding is not a
    // terminator here): 1292. Text with a numeric prefix reports the target
    // precision (`decimal(7,4)`); text without one reports `DECIMAL`.
    if decimal_target && let sealdb_types::Datum::Bytes(bytes) = value {
        let text = String::from_utf8_lossy(bytes);
        if sealdb_types::mydecimal::MyDecimal::parse(&text).is_err() {
            let digits = text.trim_start_matches(['+', '-']);
            let has_prefix = digits.starts_with(|c: char| c.is_ascii_digit());
            let message = if has_prefix {
                format!(
                    "Truncated incorrect decimal({},{}) value: '{text}'",
                    ft.flen,
                    ft.decimal.max(0)
                )
            } else {
                format!("Truncated incorrect DECIMAL value: '{text}'")
            };
            return Err(Error::new(sealdb_errno::ERR_TRUNCATED_WRONG_VALUE, message));
        }
    }
    // A DOUBLE target reads a BINARY(N) value as text up to the NUL padding.
    if ft.eval_type() == EvalType::Real
        && let sealdb_types::Datum::Bytes(bytes) = value
        && let Some(end) = bytes.iter().position(|b| *b == 0)
    {
        let text = String::from_utf8_lossy(&bytes[..end]);
        let number: f64 = text.trim().parse().map_err(|_| {
            Error::new(
                sealdb_errno::ERR_TRUNCATED_WRONG_VALUE,
                format!(
                    "Truncated incorrect DOUBLE value: '{}'",
                    sealdb_errno::error_value(&String::from_utf8_lossy(bytes))
                ),
            )
        })?;
        return Ok(sealdb_types::Datum::F64(
            if ft.tp == sealdb_types::field_type::TYPE_FLOAT {
                f64::from(number as f32)
            } else {
                number
            },
        ));
    }
    // Text/binary → integer runs through MySQL's string-to-number conversion.
    // The reorg is strict about the text: anything that is not a whole number
    // fails with 1292 `Truncated incorrect DOUBLE value` (TiDB parses the text
    // as one float, so trailing junk is an error, not a truncation). A JSON
    // source contributes the document's scalar instead of its raw text.
    if ft.eval_type() == EvalType::Int
        && matches!(
            value,
            sealdb_types::Datum::Bytes(_) | sealdb_types::Datum::Bit(_)
        )
    {
        let raw_text = datum_text(value);
        // BINARY(N) is zero padded: the NUL bytes terminate the text (TiDB reads
        // `b'123\0…'` as 123, no truncation warning).
        let text = match raw_text.find('\0') {
            Some(end) => raw_text[..end].to_string(),
            None => raw_text.clone(),
        };
        let number: Option<f64> = if old_ft.tp == sealdb_types::field_type::TYPE_JSON {
            match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(serde_json::Value::Bool(b)) => Some(if b { 1.0 } else { 0.0 }),
                Ok(serde_json::Value::Number(n)) => n.as_f64().filter(|v| v.is_finite()),
                Ok(serde_json::Value::String(s)) => match number_text(&s) {
                    Some(v) => Some(v),
                    None => {
                        let msg = format!(
                            "Truncated incorrect DOUBLE value: '{}'",
                            sealdb_errno::error_value(&s)
                        );
                        if strict_sql_mode() {
                            return Err(Error::new(sealdb_errno::ERR_TRUNCATED_WRONG_VALUE, msg));
                        }
                        note_number_warning(reorg_warnings, msg);
                        return Ok(zero_integer_datum(ft));
                    }
                },
                _ => {
                    let msg = format!(
                        "Truncated incorrect INTEGER value: '{}'",
                        sealdb_errno::error_value(&text)
                    );
                    if strict_sql_mode() {
                        return Err(Error::new(sealdb_errno::ERR_TRUNCATED_WRONG_VALUE, msg));
                    }
                    note_number_warning(reorg_warnings, msg);
                    return Ok(zero_integer_datum(ft));
                }
            }
        } else {
            number_text(&text)
        };
        let Some(number) = number else {
            // TiDB quotes the raw column value (BINARY padding included).
            let msg = format!(
                "Truncated incorrect DOUBLE value: '{}'",
                sealdb_errno::error_value(&raw_text)
            );
            if strict_sql_mode() {
                return Err(Error::new(sealdb_errno::ERR_TRUNCATED_WRONG_VALUE, msg));
            }
            note_number_warning(reorg_warnings, msg);
            return Ok(zero_integer_datum(ft));
        };
        // MySQL truncates the fractional part toward zero.
        let truncated = number.trunc();
        if ft.tp == sealdb_types::field_type::TYPE_YEAR {
            return year_column_value(truncated as i128, col_name, text, reorg_warnings);
        }
        if let Some((min, max)) = integer_bounds(ft) {
            let n = clamp_i128(truncated);
            if n < min || n > max || (ft.is_unsigned() && truncated < 0.0) {
                let shown = if old_ft.tp == sealdb_types::field_type::TYPE_JSON {
                    go_float_string(n as f64)
                } else {
                    n.to_string()
                };
                let msg = format!("constant {shown} overflows {}", integer_target_name(ft));
                if strict_sql_mode() {
                    return Err(Error::new(sealdb_errno::ERR_DATA_OUT_OF_RANGE, msg));
                }
                reorg_warnings.push((sealdb_errno::ERR_DATA_OUT_OF_RANGE, msg));
                return Ok(integer_datum_clamped(n.clamp(min, max), min));
            }
            return Ok(integer_datum_clamped(n, min));
        }
    }
    // A non-integer source that does not fit the integer target reports TiDB
    // `ErrDataOutOfRange` (1690) `constant <x> overflows <type>` — as an error
    // in strict mode, as a clamped warning otherwise. Integer→integer keeps
    // the 1265 pre-check form below.
    let old_is_integer = matches!(
        old_ft.tp,
        sealdb_types::field_type::TYPE_TINY
            | sealdb_types::field_type::TYPE_SHORT
            | sealdb_types::field_type::TYPE_INT24
            | sealdb_types::field_type::TYPE_LONG
            | sealdb_types::field_type::TYPE_LONG_LONG
    );
    if let Some((min, max)) = integer_bounds(ft)
        && !old_is_integer
        && let Some(text) = integer_overflow_text(value, old_ft, ft, min, max)
    {
        let msg = format!("constant {text} overflows {}", integer_target_name(ft));
        if strict_sql_mode() {
            return Err(Error::new(sealdb_errno::ERR_DATA_OUT_OF_RANGE, msg));
        }
        reorg_warnings.push((sealdb_errno::ERR_DATA_OUT_OF_RANGE, msg));
        let clamped = match value {
            sealdb_types::Datum::F64(v) => (*v).round() as i128,
            sealdb_types::Datum::Time(t) => t.to_number() as i128,
            sealdb_types::Datum::I64(v) => *v as i128,
            sealdb_types::Datum::U64(v) => *v as i128,
            sealdb_types::Datum::Enum(e) => e.number as i128,
            sealdb_types::Datum::Bytes(bytes) | sealdb_types::Datum::Bit(bytes) => {
                String::from_utf8_lossy(bytes).trim().parse().unwrap_or(0)
            }
            _ => decimal_int_i128(value).unwrap_or(0),
        }
        .clamp(min, max);
        return Ok(if min >= 0 {
            sealdb_types::Datum::U64(clamped as u64)
        } else {
            sealdb_types::Datum::I64(clamped as i64)
        });
    }
    // TiDB `KindMysqlBit` → string/blob/varbinary uses the unsigned decimal
    // spelling (`b'10101'` → `21`), while `KindBinaryLiteral` keeps raw bytes.
    // SealDB stores both as `Datum::Bit`; `Datum::cast` keeps raw bytes for
    // BLOB/VARBINARY so hex literals insert correctly. Column reorg from a
    // BIT source must take the MysqlBit path instead.
    let bit_to_binary_text = matches!(
        ft.tp,
        sealdb_types::field_type::TYPE_BLOB
            | sealdb_types::field_type::TYPE_TINY_BLOB
            | sealdb_types::field_type::TYPE_MEDIUM_BLOB
            | sealdb_types::field_type::TYPE_LONG_BLOB
    ) || (matches!(
        ft.tp,
        sealdb_types::field_type::TYPE_VAR_STRING
            | sealdb_types::field_type::TYPE_VARCHAR
            | sealdb_types::field_type::TYPE_STRING
    ) && ft.charset == "binary");
    let mut out = if bit_to_binary_text && let sealdb_types::Datum::Bit(bytes) = value {
        let n = bytes.iter().fold(0u64, |acc, b| (acc << 8) | u64::from(*b));
        let mut text = n.to_string().into_bytes();
        // `BINARY(N)` is fixed-length: zero-pad / truncate like `Datum::cast`.
        if ft.tp == sealdb_types::field_type::TYPE_STRING && ft.flen > 0 {
            let len = ft.flen as usize;
            if text.len() != len {
                text.resize(len, 0);
            }
        }
        sealdb_types::Datum::Bytes(text)
    } else {
        value.cast(ft)?
    };
    // FLOAT(M,D) / DOUBLE(M,D) keep D decimal digits: the reorg rounds the
    // stored value (`36.43` into FLOAT(6,1) is `36.4`).
    if matches!(
        ft.tp,
        sealdb_types::field_type::TYPE_FLOAT | sealdb_types::field_type::TYPE_DOUBLE
    ) && ft.decimal > 0
        && let sealdb_types::Datum::F64(v) = out
    {
        let scale = 10f64.powi(ft.decimal.min(30));
        let rounded = (v * scale).round() / scale;
        out = sealdb_types::Datum::F64(if ft.tp == sealdb_types::field_type::TYPE_FLOAT {
            f64::from(rounded as f32)
        } else {
            rounded
        });
    }
    // Non-strict reorg clamps an out-of-range constant and records a 1690
    // warning instead of failing the `ALTER`.
    if let Some((min, max)) = integer_bounds(ft) {
        let observed = match &out {
            sealdb_types::Datum::I64(v) => Some(*v as i128),
            sealdb_types::Datum::U64(v) => Some(*v as i128),
            _ => None,
        };
        if let Some(observed) = observed
            && (observed < min || observed > max)
        {
            // Strict mode fails the reorg on the first out-of-range value
            // (1265); outside strict mode TiDB clamps and warns (1690).
            if strict_sql_mode() {
                return Err(Error::new(
                    sealdb_errno::ERR_WARN_DATA_TRUNCATED,
                    format!(
                        "Data truncated for column '{col_name}', value is '{}'",
                        datum_text(value)
                    ),
                ));
            }
            reorg_warnings.push((
                sealdb_errno::ERR_DATA_OUT_OF_RANGE,
                format!("constant {observed} overflows {}", integer_target_name(ft)),
            ));
            let clamped = observed.clamp(min, max);
            out = if min >= 0 {
                sealdb_types::Datum::U64(clamped as u64)
            } else {
                sealdb_types::Datum::I64(clamped as i64)
            };
        }
    }
    if ft.eval_type() == EvalType::String
        && ft.flen > 0
        && let sealdb_types::Datum::Bytes(bytes) = &mut out
    {
        let max = ft.flen as usize;
        if bytes.len() > max {
            bytes.truncate(max);
        }
    }
    // TIMESTAMP columns store UTC: a wall clock coming from another type is
    // read in the session zone and shifted (a TIMESTAMP source is already UTC).
    if ft.tp == sealdb_types::field_type::TYPE_TIMESTAMP
        && old_ft.tp != sealdb_types::field_type::TYPE_TIMESTAMP
        && let sealdb_types::Datum::Time(t) = out
    {
        let mut t = t;
        t.tp = sealdb_types::TimeType::Timestamp;
        t = sealdb_expression::session_local_to_utc(t)?;
        t.tp = sealdb_types::TimeType::Timestamp;
        out = sealdb_types::Datum::Time(t);
    }
    // ENUM/SET rows persist the member index / bitmask, so a conversion that
    // produced label text (`'a'`, `'a,b'`) carries both halves into the row.
    if matches!(ft.tp, TYPE_ENUM | TYPE_SET) && !matches!(out, sealdb_types::Datum::Enum(_)) {
        let label = match &out {
            sealdb_types::Datum::Bytes(bytes) => bytes.clone(),
            other => datum_text(other).into_bytes(),
        };
        let number = ft.enum_set_number(&label);
        out = sealdb_types::Datum::Enum(sealdb_types::EnumValue { label, number });
    }
    Ok(out)
}

/// TiDB's JSON text for a temporal value: the display form with the stored
/// microseconds always rendered as six digits (`19:38:25.001` → `19:38:25.001000`).
fn json_temporal_text(t: &sealdb_types::Time) -> String {
    let text = t.to_string();
    if t.micro == 0 {
        return text;
    }
    match text.split_once('.') {
        Some((_, frac)) if frac.len() >= 6 => text,
        Some((base, frac)) => format!("{base}.{frac:0<6}"),
        None => format!("{text}.{:06}", t.micro),
    }
}

/// A JSON value's text for a temporal target: strings are unquoted, numbers keep
/// their text, and everything else keeps the raw document text so the target's
/// `Incorrect <type> value` error reports it verbatim. A TIME target reports the
/// numeric form of the error (`Truncated incorrect time value`).
fn json_temporal_source(bytes: &[u8], ft: &FieldType) -> Result<sealdb_types::Datum> {
    let raw = String::from_utf8_lossy(bytes).into_owned();
    match serde_json::from_str::<serde_json::Value>(&raw) {
        Ok(serde_json::Value::String(s)) => Ok(sealdb_types::Datum::Bytes(s.into_bytes())),
        Ok(serde_json::Value::Number(n)) => {
            Ok(sealdb_types::Datum::Bytes(n.to_string().into_bytes()))
        }
        _ => {
            if ft.tp == sealdb_types::field_type::TYPE_DURATION {
                return Err(Error::new(
                    sealdb_errno::ERR_TRUNCATED_WRONG_VALUE,
                    format!(
                        "Truncated incorrect time value: '{}'",
                        sealdb_errno::error_value(&raw)
                    ),
                ));
            }
            let kind = match ft.tp {
                sealdb_types::field_type::TYPE_DATE => "date",
                sealdb_types::field_type::TYPE_TIMESTAMP => "timestamp",
                _ => "datetime",
            };
            Err(Error::new(
                sealdb_errno::ERR_TRUNCATED_WRONG_VALUE,
                format!(
                    "Incorrect {kind} value: '{}'",
                    sealdb_errno::error_value(&raw)
                ),
            ))
        }
    }
}

/// TiDB's JSON → numeric conversion: a boolean is 1/0, a number keeps its text,
/// a string contributes its unquoted content (1292 when it is not a number) and
/// an object/array/`null` document fails with its raw text.
fn json_numeric_source(bytes: &[u8], ft: &FieldType) -> Result<sealdb_types::Datum> {
    let raw = String::from_utf8_lossy(bytes).into_owned();
    let decimal_target = ft.eval_type() == EvalType::Decimal;
    let invalid_text = |shown: &str| {
        let message = if decimal_target {
            let digits = shown.trim_start_matches(['+', '-']);
            if digits.starts_with(|c: char| c.is_ascii_digit()) {
                format!(
                    "Truncated incorrect decimal({},{}) value: '{shown}'",
                    ft.flen,
                    ft.decimal.max(0)
                )
            } else {
                format!("Truncated incorrect DECIMAL value: '{shown}'")
            }
        } else {
            format!("Truncated incorrect DOUBLE value: '{shown}'")
        };
        Error::new(sealdb_errno::ERR_TRUNCATED_WRONG_VALUE, message)
    };
    match serde_json::from_str::<serde_json::Value>(&raw) {
        Ok(serde_json::Value::Bool(b)) => Ok(sealdb_types::Datum::I64(if b { 1 } else { 0 })),
        Ok(serde_json::Value::Number(n)) => {
            Ok(sealdb_types::Datum::Bytes(n.to_string().into_bytes()))
        }
        Ok(serde_json::Value::String(s)) => {
            let numeric = if decimal_target {
                sealdb_types::mydecimal::MyDecimal::parse(&s).is_ok()
            } else {
                s.trim().parse::<f64>().is_ok()
            };
            if numeric {
                Ok(sealdb_types::Datum::Bytes(s.into_bytes()))
            } else {
                Err(invalid_text(&s))
            }
        }
        // A JSON object/array/`null` has no scalar form; TiDB reports the raw
        // document text (and says FLOAT rather than DOUBLE for a real target).
        _ => Err(Error::new(
            sealdb_errno::ERR_TRUNCATED_WRONG_VALUE,
            if decimal_target {
                format!(
                    "Truncated incorrect DECIMAL value: '{}'",
                    sealdb_errno::error_value(&raw)
                )
            } else {
                format!(
                    "Truncated incorrect FLOAT value: '{}'",
                    sealdb_errno::error_value(&raw)
                )
            },
        )),
    }
}

/// `-258.1234500` → `-258.12345` (JSON numbers carry no scale padding).
fn trim_decimal_zeros(text: &str) -> String {
    if !text.contains('.') {
        return text.to_string();
    }
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    trimmed.to_string()
}

/// Number of significant digits in the integer part of a numeric value/// (`0.5` → 0, `200805.11` → 6). `None` for values that convert through text.
fn integer_digit_count(value: &sealdb_types::Datum) -> Option<u32> {
    fn digits(magnitude: u128) -> u32 {
        if magnitude == 0 {
            0
        } else {
            magnitude.ilog10() + 1
        }
    }
    match value {
        sealdb_types::Datum::I64(v) => Some(digits(v.unsigned_abs() as u128)),
        sealdb_types::Datum::U64(v) => Some(digits(*v as u128)),
        sealdb_types::Datum::Bit(bytes) => {
            let magnitude = bytes.iter().fold(0u64, |acc, b| (acc << 8) | u64::from(*b));
            Some(digits(magnitude as u128))
        }
        sealdb_types::Datum::F64(v) => {
            if !v.is_finite() {
                return None;
            }
            let magnitude = v.trunc().abs();
            if magnitude < 1.0 {
                Some(0)
            } else if magnitude < u128::MAX as f64 {
                Some(digits(magnitude as u128))
            } else {
                Some(40)
            }
        }
        sealdb_types::Datum::Decimal(d) => {
            let text = d.to_string();
            let unsigned = text.trim_start_matches('-');
            let integer = unsigned.split('.').next().unwrap_or("0");
            let trimmed = integer.trim_start_matches('0');
            Some(trimmed.len() as u32)
        }
        _ => None,
    }
}

/// Rounded numeric value used for a YEAR conversion (TiDB rounds first, then
/// applies the 2-digit year mapping).
///
/// A date/datetime/timestamp source contributes its year component (`DATE
/// '2019-01-02'` → `2019`), while a TIME source reads as its numeric duration
/// (`'740:00:12'` → `7400012`, out of range), matching TiDB's reorg casts.
fn year_source_value(value: &sealdb_types::Datum, old_tp: u8) -> Option<i128> {
    match value {
        sealdb_types::Datum::I64(v) => Some(*v as i128),
        sealdb_types::Datum::Bool(v) => Some(i128::from(*v)),
        sealdb_types::Datum::Year(v) => Some(*v as i128),
        sealdb_types::Datum::U64(v) => Some(*v as i128),
        sealdb_types::Datum::F64(v) => Some(v.round() as i128),
        sealdb_types::Datum::Decimal(d) => decimal_round_i128(&d.to_string()),
        sealdb_types::Datum::Time(t) => Some(
            if matches!(
                old_tp,
                sealdb_types::field_type::TYPE_DATE
                    | sealdb_types::field_type::TYPE_DATETIME
                    | sealdb_types::field_type::TYPE_TIMESTAMP
                    | sealdb_types::field_type::TYPE_YEAR
            ) {
                t.year as i128
            } else {
                t.to_number() as i128
            },
        ),
        sealdb_types::Datum::Bytes(bytes) | sealdb_types::Datum::Bit(bytes) => {
            String::from_utf8_lossy(bytes).trim().parse().ok()
        }
        sealdb_types::Datum::Enum(e) => Some(e.number as i128),
        sealdb_types::Datum::Null => None,
    }
}

/// Map a rounded value onto the YEAR column's 2-digit rule.
fn year_column_value(
    n: i128,
    col_name: &str,
    value_text: String,
    reorg_warnings: &mut Vec<(i32, String)>,
) -> Result<sealdb_types::Datum> {
    let year = match n {
        0 => 0,
        1..=69 => 2000 + n,
        70..=99 => 1900 + n,
        1901..=2155 => n,
        _ => {
            let msg =
                format!("Out of range value for column '{col_name}', the value is '{value_text}'");
            // Strict mode rejects the reorg; otherwise the year becomes 0 with
            // a 1264 warning (suite: TIME '12:13:14' under `sql_mode=''`).
            if strict_sql_mode() {
                return Err(Error::new(sealdb_errno::ERR_WARN_DATA_OUT_OF_RANGE, msg));
            }
            reorg_warnings.push((sealdb_errno::ERR_WARN_DATA_OUT_OF_RANGE, msg));
            return Ok(sealdb_types::Datum::Year(0));
        }
    };
    Ok(sealdb_types::Datum::Year(year as i64))
}

/// A numeric datum that reads as the temporal zero value.
fn zero_number(d: &sealdb_types::Datum) -> bool {
    match d {
        sealdb_types::Datum::I64(v) => *v == 0,
        sealdb_types::Datum::U64(v) => *v == 0,
        sealdb_types::Datum::F64(v) => *v == 0.0,
        // A YEAR column stores 0 as its own datum; TiDB still reads it as the
        // numeric zero when converting to DATE/DATETIME.
        sealdb_types::Datum::Year(v) => *v == 0,
        sealdb_types::Datum::Decimal(d) => d.to_f64().map(|v| v == 0.0).unwrap_or(false),
        _ => false,
    }
}

/// `CURRENT_TIMESTAMP` as a stored TIMESTAMP value (UTC wall clock). TiDB uses
/// it when a NULL of another type lands in a NOT NULL TIMESTAMP column.
fn current_timestamp_value(ft: &FieldType) -> Result<sealdb_types::time::Time> {
    let (secs, micro) = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.as_secs() as i64, d.subsec_micros()))
        .unwrap_or((0, 0));
    // The substitution behaves like `NOW()`: a session-local wall clock that
    // `convert_column_value` later shifts into UTC storage. Handing it a UTC
    // clock instead would shift it a second time and store `now - offset`.
    let mut t = sealdb_expression::utc_to_session_local(sealdb_types::time::Time::from_unix_secs(
        secs,
        sealdb_types::TimeType::Timestamp,
    ))?;
    t.tp = sealdb_types::TimeType::Timestamp;
    let fsp = ft.decimal.clamp(0, 6) as i8;
    t.fsp = fsp;
    if fsp > 0 {
        t.micro = micro;
    }
    Ok(t)
}

/// The zero value of a temporal target type.
fn zero_temporal(ft: &FieldType) -> sealdb_types::Datum {
    let mut t = sealdb_types::time::Time::new(0, 0, 0, 0, 0, 0);
    t.tp = match ft.tp {
        sealdb_types::field_type::TYPE_DATE => sealdb_types::TimeType::Date,
        sealdb_types::field_type::TYPE_TIMESTAMP => sealdb_types::TimeType::Timestamp,
        _ => sealdb_types::TimeType::Datetime,
    };
    t.fsp = ft.decimal.clamp(0, 6) as i8;
    sealdb_types::Datum::Time(t)
}

/// Parse a full numeric spelling the way MySQL's string-to-number conversion
/// does: the whole text (after trimming) has to be one finite float.
fn number_text(text: &str) -> Option<f64> {
    text.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

fn note_number_warning(reorg_warnings: &mut Vec<(i32, String)>, message: String) {
    reorg_warnings.push((sealdb_errno::ERR_TRUNCATED_WRONG_VALUE, message));
}

fn zero_integer_datum(ft: &FieldType) -> sealdb_types::Datum {
    if ft.is_unsigned() {
        sealdb_types::Datum::U64(0)
    } else {
        sealdb_types::Datum::I64(0)
    }
}

/// Saturating float→i128 so huge spellings still report an overflow (1690)
/// instead of wrapping.
fn clamp_i128(v: f64) -> i128 {
    if v >= i128::MAX as f64 {
        i128::MAX
    } else if v <= i128::MIN as f64 {
        i128::MIN
    } else {
        v as i128
    }
}

fn integer_datum_clamped(n: i128, min: i128) -> sealdb_types::Datum {
    if min >= 0 {
        sealdb_types::Datum::U64(n as u64)
    } else {
        sealdb_types::Datum::I64(n as i64)
    }
}

/// Round a decimal spelling (`-258.1234500`) to its nearest integer.
fn decimal_round_i128(text: &str) -> Option<i128> {
    let (negative, rest) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (int_part, frac) = rest.split_once('.').unwrap_or((rest, ""));
    let magnitude: i128 = int_part.parse().ok()?;
    let round_up = frac.bytes().next().is_some_and(|digit| digit >= b'5');
    let rounded = if round_up { magnitude + 1 } else { magnitude };
    Some(if negative { -rounded } else { rounded })
}

/// Integer target spelling inside `constant <x> overflows <type>`: TiDB keeps
/// the signed family name even for `BIGINT UNSIGNED`.
fn integer_target_name(ft: &FieldType) -> String {
    ft.type_name().trim_end_matches(" unsigned").to_string()
}

/// TiDB `constant <x> overflows <type>` payload for a value whose *source* is
/// not an integer (the integer-source overflow keeps the 1265 form below).
/// Returns `None` when the value fits (or cannot be judged here).
fn integer_overflow_text(
    value: &sealdb_types::Datum,
    old_ft: &FieldType,
    ft: &FieldType,
    min: i128,
    max: i128,
) -> Option<String> {
    let fits = |n: i128| n >= min && n <= max;
    match value {
        sealdb_types::Datum::Bool(_) => None,
        sealdb_types::Datum::Decimal(d) => {
            let text = d.to_string();
            // TiDB converts a negative decimal to an unsigned target before
            // rounding, so the original spelling is what it reports.
            if ft.is_unsigned() && text.starts_with('-') {
                return Some(text);
            }
            let n = decimal_int_i128(value)?;
            (!fits(n)).then(|| n.to_string())
        }
        sealdb_types::Datum::F64(v) => {
            let n = v.round() as i128;
            if (ft.is_unsigned() && *v < 0.0) || !fits(n) {
                Some(go_float_string(n as f64))
            } else {
                None
            }
        }
        sealdb_types::Datum::Time(t) => {
            let n = t.to_number() as i128;
            (!fits(n)).then(|| n.to_string())
        }
        sealdb_types::Datum::Bytes(bytes) | sealdb_types::Datum::Bit(bytes) => {
            let text = String::from_utf8_lossy(bytes);
            let text = text.trim();
            if let Ok(n) = text.parse::<i128>() {
                return (!fits(n)).then(|| n.to_string());
            }
            // A JSON numeric value converts through float64, so TiDB reports
            // its integer with Go's float spelling.
            let v: f64 = text.parse().ok()?;
            if !v.is_finite() {
                return None;
            }
            let n = v.round() as i128;
            if fits(n) && !(ft.is_unsigned() && v < 0.0) {
                return None;
            }
            Some(if old_ft.tp == sealdb_types::field_type::TYPE_JSON {
                go_float_string(n as f64)
            } else {
                n.to_string()
            })
        }
        sealdb_types::Datum::Enum(e) => {
            let n = e.number as i128;
            (!fits(n)).then(|| n.to_string())
        }
        sealdb_types::Datum::I64(v) => (!fits(*v as i128)).then(|| v.to_string()),
        sealdb_types::Datum::Year(v) => (!fits(*v as i128)).then(|| v.to_string()),
        sealdb_types::Datum::U64(v) => (!fits(*v as i128)).then(|| v.to_string()),
        sealdb_types::Datum::Null => None,
    }
}

/// Integer part of a decimal value, truncated toward zero.
fn decimal_int_i128(value: &sealdb_types::Datum) -> Option<i128> {
    let sealdb_types::Datum::Decimal(d) = value else {
        return None;
    };
    let text = d.to_string();
    let (negative, rest) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.as_str()),
    };
    let int_part = rest.split('.').next()?;
    let magnitude: i128 = int_part.parse().ok()?;
    Some(if negative { -magnitude } else { magnitude })
}

/// Go's `%v` spelling of a float (`strconv.FormatFloat(f, 'g', -1, 64)`), which
/// TiDB uses in `constant <x> overflows <type>` messages: exponent form when
/// the decimal exponent is below -4 or at least 6, two-digit exponent.
fn go_float_string(v: f64) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    let formatted = format!("{v:e}");
    let (mantissa, exponent) = formatted
        .split_once('e')
        .expect("LowerExp always writes an exponent");
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let negative = mantissa.starts_with('-');
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let body = if !(-4..6).contains(&exponent) {
        let (head, tail) = digits.split_at(1);
        let mantissa = if tail.is_empty() {
            head.to_string()
        } else {
            format!("{head}.{tail}")
        };
        format!(
            "{mantissa}e{}{:02}",
            if exponent < 0 { '-' } else { '+' },
            exponent.abs()
        )
    } else if exponent >= 0 {
        let int_len = exponent as usize + 1;
        if digits.len() <= int_len {
            format!("{digits}{}", "0".repeat(int_len - digits.len()))
        } else {
            format!("{}.{}", &digits[..int_len], &digits[int_len..])
        }
    } else {
        format!("0.{}{}", "0".repeat((-exponent - 1) as usize), digits)
    };
    if negative { format!("-{body}") } else { body }
}

/// Numeric value of a decoded integer datum.
fn integer_datum(value: &sealdb_types::Datum) -> Option<i128> {
    match value {
        sealdb_types::Datum::I64(v) => Some(*v as i128),
        sealdb_types::Datum::U64(v) => Some(*v as i128),
        _ => None,
    }
}

/// TiDB `sql_mode` strictness for reorg conversions.
fn strict_sql_mode() -> bool {
    sealdb_expression::sql_mode_flag("STRICT_TRANS_TABLES")
        || sealdb_expression::sql_mode_flag("STRICT_ALL_TABLES")
}

/// Row value as the reorg error message spells it.
fn datum_text(value: &sealdb_types::Datum) -> String {
    match value {
        sealdb_types::Datum::Null => "NULL".to_string(),
        sealdb_types::Datum::I64(v) => v.to_string(),
        sealdb_types::Datum::Bool(v) => v.to_string(),
        sealdb_types::Datum::Year(v) => v.to_string(),
        sealdb_types::Datum::U64(v) => v.to_string(),
        sealdb_types::Datum::F64(v) => sealdb_types::Datum::F64(*v).display(),
        sealdb_types::Datum::Decimal(d) => d.to_string(),
        sealdb_types::Datum::Bit(b) | sealdb_types::Datum::Bytes(b) => {
            String::from_utf8_lossy(b).into_owned()
        }
        sealdb_types::Datum::Enum(e) => String::from_utf8_lossy(&e.label).into_owned(),
        sealdb_types::Datum::Time(t) => t.to_string(),
    }
}

/// The textual decimal form of a datum and its scale, for DECIMAL scale
/// truncation warnings. `None` for values that do not carry a decimal spelling.
fn decimal_source_scale(value: &sealdb_types::Datum) -> Option<(String, usize)> {
    match value {
        sealdb_types::Datum::Decimal(d) => Some((d.to_string(), d.frac_digits().max(0) as usize)),
        sealdb_types::Datum::Bytes(bytes) | sealdb_types::Datum::Bit(bytes) => {
            let text = String::from_utf8_lossy(bytes).trim().to_string();
            if sealdb_types::mydecimal::MyDecimal::parse(&text).is_err() {
                return None;
            }
            let scale = text
                .split_once('.')
                .map(|(_, frac)| frac.len())
                .unwrap_or(0);
            Some((text, scale))
        }
        _ => None,
    }
}

/// Whether `name` is part of the table's PRIMARY KEY (including the clustered
/// handle column).
fn is_primary_key_column(info: &TableInfo, name: &str) -> bool {
    info.indices.iter().any(|index| {
        index.primary
            && index
                .columns
                .iter()
                .any(|col| col.name.o().eq_ignore_ascii_case(name))
    })
}

/// TiDB `isClusteredPKColumn`: the column is the integer row handle
/// (`pk_is_handle`) or part of the common handle's PRIMARY index.
fn is_clustered_pk_column(info: &TableInfo, name: &str) -> bool {
    if info.pk_is_handle {
        return info
            .handle_column()
            .is_some_and(|col| col.name.o().eq_ignore_ascii_case(name));
    }
    info.common_handle && is_primary_key_column(info, name)
}

/// TiDB `Column.IsPKHandleColumn`: this very column is the integer row handle.
fn is_pk_handle_column(info: &TableInfo, col: &sealdb_meta::ColumnInfo) -> bool {
    info.pk_is_handle
        && info
            .handle_column()
            .is_some_and(|handle| handle.id == col.id)
}

/// TiDB `checkIndexColumn`: after changing a column to BLOB/TEXT/JSON, every
/// index on it needs a prefix shorter than the column, else 1170.
fn check_blob_index_length(
    info: &TableInfo,
    col_name: &str,
    new_ft: &FieldType,
    new_name: &str,
) -> Result<()> {
    if !crate::create_table::is_lob_type(new_ft) {
        return Ok(());
    }
    let max_prefix = lob_max_bytes(new_ft);
    for index in &info.indices {
        for ic in &index.columns {
            if !ic.name.o().eq_ignore_ascii_case(col_name) {
                continue;
            }
            let full_column = match max_prefix {
                Some(limit) => ic.length < 0 || i64::from(ic.length) > limit,
                None => ic.length < 0,
            };
            if full_column {
                return Err(Error::new(
                    ERR_BLOB_USED_AS_KEY,
                    format!(
                        "BLOB/TEXT column '{new_name}' used in key specification without a key length"
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// Maximum indexable byte length of a BLOB/TEXT family column.
fn lob_max_bytes(ft: &FieldType) -> Option<i64> {
    match ft.tp {
        sealdb_types::field_type::TYPE_TINY_BLOB => Some(255),
        sealdb_types::field_type::TYPE_BLOB => Some(65_535),
        sealdb_types::field_type::TYPE_MEDIUM_BLOB => Some(16_777_215),
        sealdb_types::field_type::TYPE_LONG_BLOB => Some(4_294_967_295),
        _ => None,
    }
}

/// TiDB `checkModifyColumnWithForeignKeyConstraint`: changing a column's type
/// must keep every foreign key's referencing/referenced pair on the same type
/// (3780). Column length/decimals may change without this check.
fn check_foreign_key_column_change(
    is: &InfoSchema,
    schema: &str,
    info: &TableInfo,
    old_col: &ColumnInfo,
    new_name: &str,
    new_ft: &FieldType,
) -> Result<()> {
    let old_ft = &old_col.field_type;
    if new_ft.tp == old_ft.tp && new_ft.flen == old_ft.flen && new_ft.decimal == old_ft.decimal {
        return Ok(());
    }
    let incompatible = |child: &str, parent: &str, name: &str| {
        Error::new(
            ERR_FK_INCOMPATIBLE_COLUMNS,
            format!(
                "Referencing column '{child}' and referenced column '{parent}' in foreign key \
                 constraint '{name}' are incompatible."
            ),
        )
    };
    // Child side: this table references another table.
    for fk in &info.foreign_keys {
        let Some(index) = fk
            .cols
            .iter()
            .position(|col| col.eq_ignore_ascii_case(old_col.name.o()))
        else {
            continue;
        };
        let Some(parent) = is.table_by_name(schema, &fk.ref_table) else {
            continue;
        };
        let ref_cols = referenced_columns(fk, parent);
        let Some(ref_name) = ref_cols.get(index) else {
            continue;
        };
        let Some(ref_col) = parent
            .columns
            .iter()
            .find(|col| col.name.o().eq_ignore_ascii_case(ref_name))
        else {
            continue;
        };
        if new_ft.tp != ref_col.field_type.tp {
            return Err(incompatible(new_name, ref_col.name.o(), &fk.name));
        }
        if !acceptable_fk_column_change(new_ft, old_ft, &ref_col.field_type) {
            return Err(Error::new(
                ERR_FK_COLUMN_CANNOT_CHANGE,
                format!(
                    "Cannot change column '{}': used in a foreign key constraint '{}'",
                    old_col.name.o(),
                    fk.name
                ),
            ));
        }
    }
    // Parent side: other tables reference this column.
    for db in is.all_schemas() {
        let db_name = db.name.o().to_string();
        if !db_name.eq_ignore_ascii_case(schema) {
            continue;
        }
        for child in is.schema_tables(&db_name) {
            for fk in &child.foreign_keys {
                if !fk.ref_table.eq_ignore_ascii_case(info.name.o()) {
                    continue;
                }
                let ref_cols = referenced_columns(fk, info);
                let Some(index) = ref_cols
                    .iter()
                    .position(|col| col.eq_ignore_ascii_case(old_col.name.o()))
                else {
                    continue;
                };
                let Some(child_name) = fk.cols.get(index) else {
                    continue;
                };
                let Some(child_col) = child
                    .columns
                    .iter()
                    .find(|col| col.name.o().eq_ignore_ascii_case(child_name))
                else {
                    continue;
                };
                if new_ft.tp != child_col.field_type.tp {
                    return Err(incompatible(child_col.name.o(), old_col.name.o(), &fk.name));
                }
                if !acceptable_fk_column_change(new_ft, old_ft, &child_col.field_type) {
                    return Err(Error::new(
                        ERR_FK_COLUMN_CANNOT_CHANGE_CHILD,
                        format!(
                            "Cannot change column '{}': used in a foreign key constraint '{}' of \
                             table '{db_name}.{}'",
                            old_col.name.o(),
                            fk.name,
                            child.name.o()
                        ),
                    ));
                }
            }
        }
    }
    Ok(())
}

/// TiDB `isAcceptableForeignKeyColumnChange`: an integer type may change its
/// display width freely; every other type may not shrink below the original or
/// the paired column, and DECIMAL must keep flen/decimals unchanged.
fn acceptable_fk_column_change(
    new_ft: &FieldType,
    original_ft: &FieldType,
    related_ft: &FieldType,
) -> bool {
    use sealdb_types::field_type::{
        TYPE_INT24, TYPE_LONG, TYPE_LONG_LONG, TYPE_NEW_DECIMAL, TYPE_SHORT, TYPE_TINY,
    };
    if matches!(
        new_ft.tp,
        TYPE_TINY | TYPE_SHORT | TYPE_INT24 | TYPE_LONG | TYPE_LONG_LONG
    ) {
        return true;
    }
    if new_ft.flen < related_ft.flen || new_ft.flen < original_ft.flen {
        return false;
    }
    if new_ft.tp == TYPE_NEW_DECIMAL
        && (new_ft.flen != original_ft.flen || new_ft.decimal != original_ft.decimal)
    {
        return false;
    }
    true
}

/// Whether `index` starts with exactly `cols` (TiDB
/// `IsIndexPrefixCovered`), the shape a foreign key needs on its local columns.
fn index_covers_columns(index: &sealdb_meta::IndexInfo, cols: &[String]) -> bool {
    index.columns.len() >= cols.len()
        && index
            .columns
            .iter()
            .zip(cols.iter())
            .all(|(index_col, col)| index_col.name.o().eq_ignore_ascii_case(col))
}

/// Columns a foreign key references: its explicit list, or the parent's
/// PRIMARY KEY columns when the DDL omitted them.
fn referenced_columns(fk: &sealdb_meta::ForeignKeyInfo, parent: &TableInfo) -> Vec<String> {
    if !fk.ref_cols.is_empty() {
        return fk.ref_cols.clone();
    }
    parent
        .indices
        .iter()
        .find(|index| index.primary)
        .map(|index| {
            index
                .columns
                .iter()
                .map(|col| col.name.o().to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn rename_table(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &AlterTableStmt,
    new_name: &TableName,
    current_db: &str,
) -> Result<()> {
    let (schema, table) = resolve_name(&stmt.table, current_db)?;
    let db = is
        .schema_by_name(&schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
    let mut info = is.table_by_name(&schema, &table).cloned().ok_or_else(|| {
        Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        )
    })?;
    let (new_schema, new_table) = resolve_name(new_name, &schema)?;
    if schema.eq_ignore_ascii_case(&new_schema) && table.eq_ignore_ascii_case(&new_table) {
        return Ok(());
    }
    // TiDB `renameTable`: a view may only be renamed inside its own schema
    // (`ErrForbidSchemaChange`), checked before the target schema exists.
    if info.is_view() && !schema.eq_ignore_ascii_case(&new_schema) {
        return Err(Error::new(
            ERR_FORBID_SCHEMA_CHANGE,
            format!("Changing schema from '{schema}' to '{new_schema}' is not allowed."),
        ));
    }
    if is.table_by_name(&new_schema, &new_table).is_some() {
        return Err(Error::new(
            ERR_TABLE_EXISTS,
            format!("Table '{new_schema}.{new_table}' already exists"),
        ));
    }
    let new_db = is
        .schema_by_name(&new_schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{new_schema}'")))?;
    info.name = CIStr::new(new_table);
    for idx in &mut info.indices {
        idx.table = info.name.clone();
    }
    if db.id == new_db.id {
        meta.update_table(db.id, &info)?;
    } else {
        meta.drop_table_or_view(db.id, info.id)?;
        meta.create_table_or_view(new_db.id, &info)?;
    }
    meta.gen_schema_version()?;
    Ok(())
}

/// `RENAME TABLE a TO b, c TO d` (TiDB `RenameTables`).
///
/// Every source is resolved against the schema as it was before the statement,
/// and every target may only collide with a table that this same statement is
/// renaming away (so `RENAME TABLE t TO tmp, t2 TO t, tmp TO t2` works).
fn rename_table_pairs(
    meta: &mut Mutator,
    is: &InfoSchema,
    pairs: &[(TableName, TableName)],
    current_db: &str,
) -> Result<()> {
    struct Planned {
        old_db_id: i64,
        old_schema: String,
        new_db_id: i64,
        new_name: String,
        info: sealdb_meta::TableInfo,
    }
    let mut planned = Vec::with_capacity(pairs.len());
    let mut sources: Vec<(String, String)> = Vec::with_capacity(pairs.len());
    for (old, new) in pairs {
        let (schema, table) = resolve_name(old, current_db)?;
        let db = is
            .schema_by_name(&schema)
            .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
        let info = is.table_by_name(&schema, &table).cloned().ok_or_else(|| {
            Error::new(
                ERR_NO_SUCH_TABLE,
                format!("Table '{schema}.{table}' doesn't exist"),
            )
        })?;
        // The multi-pair path is taken before the per-spec cached-table guard,
        // so refuse renaming a cached table here (TiDB 8242).
        if info.cached_table {
            return Err(Error::new(
                ERR_UNSUPPORTED_ON_CACHE_TABLE,
                "'Rename Table' is unsupported on cache tables.",
            ));
        }
        let (new_schema, new_table) = resolve_name(new, &schema)?;
        if info.is_view() && !schema.eq_ignore_ascii_case(&new_schema) {
            return Err(Error::new(
                ERR_FORBID_SCHEMA_CHANGE,
                format!("Changing schema from '{schema}' to '{new_schema}' is not allowed."),
            ));
        }
        let new_db = is
            .schema_by_name(&new_schema)
            .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{new_schema}'")))?;
        sources.push((schema.to_ascii_lowercase(), table.to_ascii_lowercase()));
        planned.push(Planned {
            old_db_id: db.id,
            old_schema: schema,
            new_db_id: new_db.id,
            new_name: new_table,
            info,
        });
    }
    for (pair, plan) in pairs.iter().zip(&planned) {
        let (new_schema, new_table) = resolve_name(&pair.1, &plan.old_schema)?;
        let Some(existing) = is.table_by_name(&new_schema, &new_table) else {
            continue;
        };
        let unchanged = plan.old_schema.eq_ignore_ascii_case(&new_schema)
            && plan.info.name.o().eq_ignore_ascii_case(&new_table);
        let moved_away = sources.iter().any(|(s, t)| {
            s.eq_ignore_ascii_case(&new_schema) && t.eq_ignore_ascii_case(&new_table)
        });
        if !unchanged && !moved_away && existing.id != plan.info.id {
            return Err(Error::new(
                ERR_TABLE_EXISTS,
                format!("Table '{new_schema}.{new_table}' already exists"),
            ));
        }
    }
    // Detach every source first so a target named after another source is free.
    for plan in &planned {
        meta.drop_table_or_view(plan.old_db_id, plan.info.id)?;
    }
    for plan in planned {
        let mut info = plan.info;
        info.name = CIStr::new(plan.new_name);
        for idx in &mut info.indices {
            idx.table = info.name.clone();
        }
        meta.create_table_or_view(plan.new_db_id, &info)?;
    }
    meta.gen_schema_version()?;
    Ok(())
}

/// `ALTER TABLE t ADD [CONSTRAINT name] FOREIGN KEY …` (TiDB
/// `AlterTableAddForeignKey`): metadata-only, like the CREATE TABLE path.
fn add_foreign_key_spec(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &AlterTableStmt,
    fk: &sealdb_parser::ast::ForeignKeyDef,
    current_db: &str,
) -> Result<()> {
    let (schema, table) = resolve_name(&stmt.table, current_db)?;
    let db = is
        .schema_by_name(&schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
    let mut info = is.table_by_name(&schema, &table).cloned().ok_or_else(|| {
        Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        )
    })?;
    // Session temporary tables live in the session catalog and TiDB rejects
    // ADD FOREIGN KEY on them as an unsupported DDL (8200).
    if info.temporary {
        return Err(Error::new(
            ERR_UNSUPPORTED_DDL_OPERATION,
            "Unsupported add foreign key constraint on a temporary table",
        ));
    }
    let parent_schema = fk.ref_schema.as_deref().unwrap_or(&schema);
    if let Some(parent) = is.table_by_name(parent_schema, &fk.ref_table)
        && parent.ttl.is_some()
    {
        return Err(Error::new(
            ERR_TTL_FK_REFERENCED,
            "Set TTL for a table referenced by foreign key is not allowed",
        ));
    }
    let position = info.foreign_keys.len();
    crate::create_table::add_foreign_key(&mut info, fk, position)?;
    crate::create_table::validate_fk_referenced_columns(is, &schema, &info)?;
    meta.update_table(db.id, &info)?;
    meta.gen_schema_version()?;
    Ok(())
}

/// `ALTER TABLE t DROP FOREIGN KEY name` (TiDB `AlterTableDropForeignKey`):
/// metadata-only, the constraint is removed and an unknown name reports 1091.
fn drop_foreign_key(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &AlterTableStmt,
    name: &str,
    current_db: &str,
) -> Result<()> {
    let (schema, table) = resolve_name(&stmt.table, current_db)?;
    let db = is
        .schema_by_name(&schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
    let mut info = is.table_by_name(&schema, &table).cloned().ok_or_else(|| {
        Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        )
    })?;
    let Some(pos) = info
        .foreign_keys
        .iter()
        .position(|fk| fk.name.eq_ignore_ascii_case(name))
    else {
        return Err(Error::new(
            ERR_CANT_DROP_FIELD_OR_KEY,
            format!("Can't DROP '{name}'; check that column/key exists"),
        ));
    };
    info.foreign_keys.remove(pos);
    meta.update_table(db.id, &info)?;
    meta.gen_schema_version()?;
    Ok(())
}

fn rename_index(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &AlterTableStmt,
    old_name: &str,
    new_name: &str,
    current_db: &str,
) -> Result<()> {
    let (schema, table) = resolve_name(&stmt.table, current_db)?;
    let db = is
        .schema_by_name(&schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
    let mut info = is.table_by_name(&schema, &table).cloned().ok_or_else(|| {
        Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        )
    })?;
    crate::create_table::check_index_name(new_name, false)?;
    let Some(pos) = info
        .indices
        .iter()
        .position(|idx| idx.name.o().eq_ignore_ascii_case(old_name))
    else {
        // TiDB `renameIndex` reports `ErrKeyDoesNotExist`, not the 1091 used
        // when a DROP names an unknown key.
        return Err(Error::new(
            ERR_KEY_DOES_NOT_EXIST,
            format!("Key '{old_name}' doesn't exist in table '{table}'"),
        ));
    };
    if !old_name.eq_ignore_ascii_case(new_name)
        && info
            .indices
            .iter()
            .any(|idx| idx.name.o().eq_ignore_ascii_case(new_name))
    {
        return Err(Error::new(
            ERR_DUP_KEYNAME,
            format!("Duplicate key name '{new_name}'"),
        ));
    }
    let old_index_name = info.indices[pos].name.o().to_string();
    info.indices[pos].name = CIStr::new(new_name);
    // TiDB `renameIndex` also renames the generated hidden columns
    // `_V$_<index>_<pos>` that back expression key parts, so the old name is
    // free for a later `ADD INDEX`.
    let old_prefix = format!("_V$_{old_index_name}_");
    let new_prefix = format!("_V$_{new_name}_");
    if !old_prefix.eq_ignore_ascii_case(&new_prefix) {
        let rename = |name: &str| -> Option<String> {
            let lowered = name.to_ascii_lowercase();
            lowered
                .strip_prefix(&old_prefix.to_ascii_lowercase())
                .map(|suffix| format!("{new_prefix}{suffix}"))
        };
        for col in info.columns.iter_mut() {
            if col.hidden
                && let Some(renamed) = rename(col.name.o())
            {
                col.name = CIStr::new(renamed);
            }
        }
        for ic in info.indices[pos].columns.iter_mut() {
            if let Some(renamed) = rename(ic.name.o()) {
                ic.name = CIStr::new(renamed);
            }
        }
    }
    meta.update_table(db.id, &info)?;
    meta.gen_schema_version()?;
    Ok(())
}

/// TiDB `TableInfo.GetPrimaryKey`: the explicit `PRIMARY KEY` if there is one,
/// otherwise the implicit primary key — the first `UNIQUE` index whose columns
/// are all `NOT NULL` (expression/hidden columns disqualify an index).
fn implicit_primary_key(info: &TableInfo) -> Option<i64> {
    if let Some(pk) = info.indices.iter().find(|idx| idx.primary) {
        return Some(pk.id);
    }
    info.indices
        .iter()
        .find(|idx| {
            idx.unique
                && !idx.columns.is_empty()
                && idx.columns.iter().all(|ic| {
                    info.columns.iter().any(|c| {
                        c.name.l() == ic.name.l()
                            && !c.hidden
                            && c.field_type.flag & sealdb_types::field_type::NOT_NULL_FLAG != 0
                    })
                })
        })
        .map(|idx| idx.id)
}

/// TiDB `checkInvisibleIndexOnPK` (3522): whichever index plays the primary key
/// role — explicit or the implicit first UNIQUE over NOT NULL columns — must
/// stay visible.
pub(crate) fn check_invisible_primary_key(info: &TableInfo) -> Result<()> {
    let Some(pk_id) = implicit_primary_key(info) else {
        return Ok(());
    };
    if info
        .indices
        .iter()
        .any(|idx| idx.id == pk_id && idx.invisible)
    {
        return Err(Error::new(
            ERR_PK_INDEX_CANT_BE_INVISIBLE,
            "A primary key index cannot be invisible",
        ));
    }
    Ok(())
}

fn alter_index_visibility(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &AlterTableStmt,
    name: &str,
    invisible: bool,
    current_db: &str,
) -> Result<()> {
    let (schema, table) = resolve_name(&stmt.table, current_db)?;
    let db = is
        .schema_by_name(&schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
    let mut info = is.table_by_name(&schema, &table).cloned().ok_or_else(|| {
        Error::new(
            ERR_NO_SUCH_TABLE,
            format!("Table '{schema}.{table}' doesn't exist"),
        )
    })?;
    // TiDB `TableInfo.GetPrimaryKey`: without an explicit `PRIMARY KEY`, the
    // implicit primary key is the first `UNIQUE` index whose columns are all
    // `NOT NULL`.
    let implicit_pk = implicit_primary_key(&info);
    let Some(idx) = info
        .indices
        .iter_mut()
        .find(|idx| idx.name.o().eq_ignore_ascii_case(name))
    else {
        // TiDB `validateAlterIndexVisibility`: an unknown key is 1176.
        return Err(Error::new(
            ERR_KEY_DOES_NOT_EXIST,
            format!("Key '{name}' doesn't exist in table '{}'", info.name.o()),
        ));
    };
    // TiDB `checkInvisibleIndexOnPK`: the index that plays the role of the
    // primary key cannot be hidden.
    if invisible && implicit_pk == Some(idx.id) {
        return Err(Error::new(
            ERR_PK_INDEX_CANT_BE_INVISIBLE,
            "A primary key index cannot be invisible",
        ));
    }
    idx.invisible = invisible;
    meta.update_table(db.id, &info)?;
    meta.gen_schema_version()?;
    Ok(())
}

fn column_insert_index(info: &TableInfo, position: &ColumnPosition) -> Result<usize> {
    match position {
        ColumnPosition::None => Ok(info.columns.len()),
        ColumnPosition::First => Ok(0),
        ColumnPosition::After(name) => {
            let pos = info
                .columns
                .iter()
                .position(|c| c.name.o().eq_ignore_ascii_case(name))
                .ok_or_else(|| {
                    Error::new(ERR_BAD_FIELD, format!("Unknown column '{name}' in 'AFTER'"))
                })?;
            Ok(pos + 1)
        }
    }
}

fn needs_column_move(position: &ColumnPosition, col_name: &str) -> bool {
    match position {
        ColumnPosition::None => false,
        ColumnPosition::First => true,
        ColumnPosition::After(name) => !name.eq_ignore_ascii_case(col_name),
    }
}

pub(crate) fn recompute_column_offsets(info: &mut TableInfo) {
    for (offset, col) in info.columns.iter_mut().enumerate() {
        col.offset = offset as i32;
    }
    for idx in &mut info.indices {
        for ic in &mut idx.columns {
            if let Some(col) = info
                .columns
                .iter()
                .find(|c| c.name.o().eq_ignore_ascii_case(ic.name.o()))
            {
                ic.offset = col.offset;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_alter_algorithm_warnings;
    use sealdb_errno::ERR_ALTER_OPERATION_NOT_SUPPORTED_REASON;
    use sealdb_parser::Parser;
    use sealdb_parser::ast::Statement;

    fn alter(sql: &str) -> Vec<(i32, String)> {
        let stmt = Parser::new().parse_one_stmt(sql).unwrap();
        let Statement::AlterTable(alter) = stmt else {
            panic!("expected ALTER TABLE");
        };
        resolve_alter_algorithm_warnings(&alter).unwrap()
    }

    fn alter_err(sql: &str) -> sealdb_errno::Error {
        let stmt = Parser::new().parse_one_stmt(sql).unwrap();
        let Statement::AlterTable(alter) = stmt else {
            panic!("expected ALTER TABLE");
        };
        resolve_alter_algorithm_warnings(&alter).unwrap_err()
    }

    #[test]
    fn alter_algorithm_resolution_matches_tidb() {
        // ADD INDEX supports INPLACE: INSTANT cannot be satisfied.
        let err = alter_err("alter table t add index idx_b(b), algorithm=instant");
        assert_eq!(err.code, ERR_ALTER_OPERATION_NOT_SUPPORTED_REASON);
        assert_eq!(
            err.message,
            "ALGORITHM=INSTANT is not supported. Reason: Cannot alter table by INSTANT. Try ALGORITHM=INPLACE."
        );

        // COPY is upgraded to INPLACE with warning 1846.
        let warnings = alter("alter table t add index idx_b(b), algorithm=copy");
        assert_eq!(warnings.len(), 1);
        assert_eq!(
            warnings[0],
            (
                ERR_ALTER_OPERATION_NOT_SUPPORTED_REASON,
                "ALGORITHM=COPY is not supported. Reason: Cannot alter table by COPY. Try ALGORITHM=INPLACE."
                    .to_string(),
            )
        );
        assert!(alter("alter table t add index idx_b(b), algorithm=inplace").is_empty());

        // Other operations support INSTANT: COPY/INPLACE warn, INSTANT is clean.
        let warnings = alter("alter table t add column c int, algorithm=inplace");
        assert_eq!(
            warnings[0].1,
            "ALGORITHM=INPLACE is not supported. Reason: Cannot alter table by INPLACE. Try ALGORITHM=INSTANT."
        );
        assert!(
            alter("alter table t add column c int, algorithm=copy")[0]
                .1
                .contains("Try ALGORITHM=INSTANT.")
        );
        assert!(alter("alter table t add column c int, algorithm=instant").is_empty());

        // Last ALGORITHM spec wins, regardless of position.
        assert!(
            alter("alter table t modify column a bigint, algorithm=inplace, algorithm=instant")
                .is_empty()
        );
        assert!(
            alter("alter table t algorithm=inplace, modify column a bigint, algorithm=instant")
                .is_empty()
        );

        // A mixed statement needs the strictest supported algorithm.
        let err =
            alter_err("alter table t add column c int, add index idx_c(c), algorithm=instant");
        assert_eq!(err.code, ERR_ALTER_OPERATION_NOT_SUPPORTED_REASON);

        // LOCK is accepted and does not affect algorithm resolution.
        assert!(alter("alter table t add column c int, lock=none, algorithm=instant").is_empty());
    }
}
