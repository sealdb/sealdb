#![forbid(unsafe_code)]
#![allow(clippy::module_inception)]

pub mod ast;
pub mod charset;
pub mod format;
pub mod model;
pub mod mysql;
pub mod opcode;
pub mod parser;
pub mod prepare;
pub mod sqlparser_bridge;
pub mod terror;
pub mod types;

pub use parser::{Parser, parse_to_oracle_json};
pub use sqlparser_bridge::lower::INTO_OUTFILE_MARKER;
