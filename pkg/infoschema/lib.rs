#![forbid(unsafe_code)]

pub mod infoschema;
pub mod system_view;
pub mod tables;
pub use infoschema::InfoSchema;
