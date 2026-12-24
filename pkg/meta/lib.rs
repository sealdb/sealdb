#![forbid(unsafe_code)]
#![allow(clippy::module_inception)]

pub mod meta;
pub mod model;

pub use meta::{
    Mutator, db_key, encode_hash_data_key, encode_string_data_key, is_db_key, is_table_key,
    parse_db_key, parse_table_key, table_key,
};
pub use model::{
    CheckConstraint, ClusteredIndexMode, ColumnInfo, DBInfo, ForeignKeyInfo, IndexColumn,
    IndexInfo, Job, JobState, ListInEntry, ListLiteral, PartitionDefinition, PartitionInfo,
    PartitionType, STATE_DELETE_ONLY, STATE_DELETE_REORGANIZATION, STATE_NONE, STATE_PUBLIC,
    STATE_WRITE_ONLY, STATE_WRITE_REORGANIZATION, SchemaState, SequenceInfo, TableInfo, TtlInfo,
    ViewInfo, binary_bound_bytes, binary_bound_text, clustered_index_explicit,
    clustered_index_mode, compact_datetime_literal, enable_check_constraint, escape_mysql_string,
    foreign_key_enabled, forget_hypo_index, registered_hypo_indexes, remember_hypo_index,
    render_list_string_literal, set_foreign_key_enabled, unescape_mysql_string,
    with_clustered_index_explicit, with_clustered_index_mode, with_enable_check_constraint,
};
