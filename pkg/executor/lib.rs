#![forbid(unsafe_code)]

pub mod aggfuncs;
pub mod aggregate;
pub mod analyze;
pub mod batch_point_get;
pub mod builder;
pub mod cop_client;
pub mod coprocessor;
pub mod cte;
pub mod ddl;
pub mod delete;
pub mod distsql;
pub mod explain;
pub mod grant;
pub mod index;
pub mod insert;
pub mod internal;
pub mod join;
pub mod point_get;
pub mod projection;
pub mod select;
pub mod show;
pub mod sortexec;
pub mod table_reader;
pub mod trace;
pub mod unionexec;
pub mod update;
pub mod window;

pub use builder::{ExecutorBuilder, derive_expr_collation, validate_statement_collations};
pub use ddl::DDLExec;
pub use internal::QueryResult;

/// Resolve a table reference against the catalog. References originating from
/// a view body (`permanent`) ignore session temporary tables that shadow the
/// same `(schema, name)`; ordinary statement references keep temp precedence.
pub(crate) fn table_info_for_ref<'a>(
    is: &'a sealdb_infoschema::InfoSchema,
    table: &sealdb_parser::ast::TableName,
    current_db: &str,
) -> Option<&'a sealdb_meta::TableInfo> {
    let (schema, name) = table.qualified(current_db);
    if table.permanent {
        is.permanent_table_by_name(&schema, &name)
    } else {
        is.table_by_name(&schema, &name)
    }
}
