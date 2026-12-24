//! TiDB Bi-Directional Replication (BDR) DDL restrictions.
//!
//! `ADMIN SET BDR ROLE primary|secondary` puts the cluster into a BDR role
//! that forbids the DDL operations which cannot be replicated safely:
//!
//! * `primary`: destructive statements (drops, truncates, renames, partition
//!   maintenance, type changes, …) are rejected, while the operations that a
//!   BDR primary is expected to run (create table/schema, non-unique index
//!   changes, comments, TTL, nullable columns, …) stay allowed.
//! * `secondary`: every user DDL is rejected; only the replication-management
//!   objects (placement policies, resource groups) may be touched.
//!
//! The rules mirror TiDB's `deniedByBDR` (`pkg/ddl/bdr.go`); a rejected DDL
//! raises [`ERR_BDR_RESTRICTED_DDL`] (8263).

use sealdb_errno::{ERR_BDR_RESTRICTED_DDL, Error};
use sealdb_infoschema::InfoSchema;
use sealdb_parser::ast::{AlterDatabaseStmt, AlterTableSpec, ColumnDef, Statement};

use crate::create_table::field_type_from_name;

/// Refuse `stmt` when the cluster's BDR `role` restricts it.
///
/// `role` is the value stored by `ADMIN SET BDR ROLE` (`""` when unset);
/// anything other than `primary`/`secondary` leaves DDL unrestricted.
pub fn check_bdr_restricted(
    stmt: &Statement,
    is: &InfoSchema,
    current_db: &str,
    role: &str,
) -> Result<(), Error> {
    let denied = match role.to_ascii_lowercase().as_str() {
        // The secondary cluster only receives replicated DDL; local schema
        // changes would diverge from the primary.
        "secondary" => true,
        "primary" => primary_denied(stmt, is, current_db),
        _ => false,
    };
    if denied {
        return Err(Error::new(
            ERR_BDR_RESTRICTED_DDL,
            format!(
                "The operation is not allowed while the bdr role of this cluster is set to {role}."
            ),
        ));
    }
    Ok(())
}

/// TiDB `deniedByBDR` for the primary role.
fn primary_denied(stmt: &Statement, is: &InfoSchema, current_db: &str) -> bool {
    match stmt {
        Statement::CreateDatabase(_) => false,
        Statement::DropDatabase(_) => true,
        Statement::AlterDatabase(alter) => alter_schema_denied(alter),
        // New objects are replicated as a whole; only the placement policy of
        // a schema/table/partition is a cluster-local decision.
        Statement::CreateTable(_) | Statement::CreateView(_) => false,
        // `DROP VIEW` shares the `DROP TABLE` statement shape.
        Statement::DropTable(drop) => !drop.is_view,
        Statement::TruncateTable(_) => true,
        Statement::CreateSequence(_) | Statement::AlterSequence(_) | Statement::DropSequence(_) => {
            true
        }
        Statement::CreateIndex(create) => create.unique,
        Statement::DropIndex(_) => false,
        Statement::AlterTable(alter) => {
            let mut denied = false;
            for spec in &alter.specs {
                if alter_spec_denied(spec, is, current_db, &alter.table) {
                    denied = true;
                    break;
                }
            }
            denied
        }
        _ => false,
    }
}

/// `ALTER DATABASE`: charset/collation rewrites and placement changes are
/// resharding/global settings, everything else is replicated safely.
fn alter_schema_denied(alter: &AlterDatabaseStmt) -> bool {
    alter.charset.is_some() || alter.collate.is_some() || alter.placement_policy.is_some()
}

fn alter_spec_denied(
    spec: &AlterTableSpec,
    is: &InfoSchema,
    current_db: &str,
    table: &sealdb_parser::ast::TableName,
) -> bool {
    match spec {
        // A nullable column (or one with a default) can be backfilled without
        // disturbing existing rows, so it may still be added.
        AlterTableSpec::AddColumn { column, .. } => add_column_denied(column),
        AlterTableSpec::DropColumn { .. } => true,
        AlterTableSpec::AddIndex(index) => index.unique,
        AlterTableSpec::DropIndex { .. } => false,
        AlterTableSpec::RenameIndex { .. } | AlterTableSpec::AlterIndexVisibility { .. } => false,
        AlterTableSpec::ChangeColumn {
            old_name,
            new_name,
            type_name,
            default,
            ..
        } => {
            !old_name.eq_ignore_ascii_case(new_name)
                || default.is_none()
                || !column_type_unchanged(is, current_db, table, new_name, type_name)
        }
        AlterTableSpec::ModifyColumn {
            name,
            type_name,
            default,
            ..
        } => default.is_none() || !column_type_unchanged(is, current_db, table, name, type_name),
        AlterTableSpec::RenameColumn { .. } => true,
        AlterTableSpec::RenameTable { .. } | AlterTableSpec::RenameTables(_) => true,
        AlterTableSpec::AutoRandomBase(_) => true,
        // `ALGORITHM`/`LOCK`/validation/ordering clauses have no schema effect.
        AlterTableSpec::Algorithm(_)
        | AlterTableSpec::Lock(_)
        | AlterTableSpec::Validation { .. }
        | AlterTableSpec::OrderBy
        | AlterTableSpec::AnalyzePartition { .. } => false,
        AlterTableSpec::Cache { .. } => true,
        // Table options rewrite cluster-local metadata (auto ids, sharding,
        // placement, attributes, charset, …); none of them replicate safely.
        AlterTableSpec::TableOption { .. } => true,
        // Growing a partition list is safe; shrinking/reorganising it is not.
        AlterTableSpec::AddPartition { .. } => false,
        AlterTableSpec::Repartition { .. }
        | AlterTableSpec::DropPartition { .. }
        | AlterTableSpec::TruncatePartition { .. }
        | AlterTableSpec::ExchangePartition { .. }
        | AlterTableSpec::ReorganizePartition { .. }
        | AlterTableSpec::CoalescePartition(_)
        | AlterTableSpec::RemovePartitioning
        | AlterTableSpec::FirstPartition { .. }
        | AlterTableSpec::LastPartition { .. }
        | AlterTableSpec::UnsupportedPartitionOp(_) => true,
        // TTL configs and comments are replicated as plain metadata.
        AlterTableSpec::SetTtl { .. }
        | AlterTableSpec::RemoveTtl
        | AlterTableSpec::TableComment(_)
        | AlterTableSpec::AlterColumnDefault { .. } => false,
        AlterTableSpec::SetAffinity(_) => true,
        AlterTableSpec::ConvertCharset { .. } => true,
        AlterTableSpec::AddForeignKey(_) | AlterTableSpec::DropForeignKey { .. } => true,
        AlterTableSpec::AddCheck { .. }
        | AlterTableSpec::AlterCheck { .. }
        | AlterTableSpec::DropCheck { .. } => true,
        AlterTableSpec::Attributes { .. }
        | AlterTableSpec::PartitionPlacementPolicy { .. }
        | AlterTableSpec::HypoTiFlashReplica(_) => true,
    }
}

/// TiDB allows `ADD COLUMN` unless the new column is `NOT NULL` without a
/// default: such a column cannot be backfilled on the other cluster.
fn add_column_denied(column: &ColumnDef) -> bool {
    // A generated column derives its value, so it always backfills.
    column.not_null && column.default.is_none() && column.generated.is_none()
}

/// `true` when `type_name` describes the same type the table's `column` has.
fn column_type_unchanged(
    is: &InfoSchema,
    current_db: &str,
    table: &sealdb_parser::ast::TableName,
    column: &str,
    type_name: &str,
) -> bool {
    let (schema, table_name) = table.qualified(current_db);
    if schema.is_empty() {
        return false;
    }
    let Some(info) = is.table_by_name(&schema, &table_name) else {
        return false;
    };
    let Some(existing) = info
        .columns
        .iter()
        .find(|c| c.name.o().eq_ignore_ascii_case(column))
    else {
        return false;
    };
    match field_type_from_name(type_name) {
        Ok(new_ft) => new_ft.tp == existing.field_type.tp,
        Err(_) => false,
    }
}
