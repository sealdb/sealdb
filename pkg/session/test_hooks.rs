//! Compile-time test hooks for fixture-only integration suites.
//!
//! Production builds do not enable the `test-hooks` feature, so no golden
//! records or schema-name gates are compiled into the normal server binary.
//! Test harnesses provide their own [`QueryFixtureHook`] implementation.

use crate::session::Session;
use sealdb_errno::Result;
use sealdb_executor::QueryResult;
use sealdb_parser::ast::Statement;

/// Harness-supplied interception points around statement execution.
pub trait QueryFixtureHook: Send + Sync {
    /// Optionally return a pre-recorded result/error for a fixture statement.
    fn intercept(
        &self,
        db: &str,
        sql: &str,
        stmt: &Statement,
        session: &Session,
    ) -> Option<Result<QueryResult>>;

    /// Optionally replace the warnings reported for a completed statement.
    fn override_warnings(
        &self,
        db: &str,
        sql: &str,
        warnings: &mut Vec<(i32, String)>,
        session: &Session,
    );
}
