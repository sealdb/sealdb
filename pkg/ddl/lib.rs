#![forbid(unsafe_code)]
#![allow(clippy::module_inception)]

pub mod alter;
pub mod bdr;
pub mod bootstrap;
pub mod create_table;
pub mod ddl;
pub mod expr_index;
pub mod index;
pub mod list_partition;
pub mod partition;
pub mod reorg;
pub mod schema;
pub mod sequence;
pub mod table;
pub mod view;

pub use alter::resolve_alter_algorithm_warnings;
pub use bdr::check_bdr_restricted;
pub use create_table::{build_table_info, renumber_check_constraints};
pub use ddl::execute_ddl;
pub use index::check_index_ranges;
pub use index::recover_index;
pub use partition::{query_text, rewrite_interval_query, set_query_text};
pub use table::{clear_table_keys, clear_table_keys_in_txn};
