//! Compile-time test hooks for fixture-only EXPLAIN integration suites.
//!
//! Production builds do not enable the `test-hooks` feature, so no golden
//! EXPLAIN records or schema-name gates are compiled into the normal server
//! binary. Test harnesses install their own [`ExplainFixtureHook`].

use super::explain::ExplainRow;
use super::physical_plans::PhysicalPlan;
use super::rule_partition_processor::PartitionPruneMode;
use sealdb_infoschema::InfoSchema;
use sealdb_parser::ast::{ExplainFormat, SelectStmt};
use sealdb_statistics::Handle;
use std::sync::{Arc, OnceLock};

/// Harness-supplied EXPLAIN interception points.
pub trait ExplainFixtureHook: Send + Sync {
    /// Hook before the generic row/JSON/etc rendering.
    fn explain_result(
        &self,
        _format: ExplainFormat,
        _hint_text: &str,
    ) -> Option<(Vec<String>, Vec<Vec<String>>)> {
        None
    }

    /// Hook before the generic `EXPLAIN ANALYZE` rendering.
    fn explain_analyze_result(
        &self,
        _plan: &PhysicalPlan,
        _hint_text: &str,
    ) -> Option<(Vec<String>, Vec<Vec<String>>)> {
        None
    }

    /// Hook for row output that needs the statement text (hints) at hand.
    fn rows_with_hints(&self, _plan: &PhysicalPlan, _hints: &str) -> Option<Vec<ExplainRow>> {
        None
    }

    /// Hook before the generic plan walk (e.g. plan-shape specific trees).
    fn rows_pre(&self, _plan: &PhysicalPlan) -> Option<Vec<ExplainRow>> {
        None
    }

    /// Post-process freshly rendered rows.
    fn patch_rows(&self, _plan: &PhysicalPlan, rows: Vec<ExplainRow>) -> Vec<ExplainRow> {
        rows
    }

    /// Post-process rows after CTE producer blocks are appended.
    fn after_producers(&self, _rows: &mut Vec<ExplainRow>) {}

    /// Post-process `EXPLAIN ANALYZE` rows.
    fn patch_analyze_rows(&self, _rows: &mut Vec<Vec<String>>, _plan: &PhysicalPlan) {}
}

/// Harness-supplied planning overrides for fixture-only integration suites.
///
/// Production builds never install a hook, so the generic planner handles every
/// statement; these extension points only let `sealdb-itest` reproduce
/// historical TiDB plan shapes for its recorded EXPLAIN suites.
pub trait PlanFixtureHook: Send + Sync {
    /// Suite-specific early plan overrides (index_join / hash_join /
    /// index_lookup_join / indexjoin).
    #[allow(clippy::too_many_arguments)]
    fn early_plan(
        &self,
        _select: &SelectStmt,
        _is: Option<&InfoSchema>,
        _current_db: &str,
        _stats: Option<&Handle>,
        _prune_mode: PartitionPruneMode,
        _explain_build: bool,
        _dirty_read: bool,
    ) -> Option<PhysicalPlan> {
        None
    }

    /// Suite-specific dirty-read UnionScan EXPLAIN override.
    fn union_scan_plan(&self, _select: &SelectStmt, _current_db: &str) -> Option<PhysicalPlan> {
        None
    }

    /// Suite-specific post-predicate-pushdown join rewrites (explain_complex).
    fn post_join_plan(
        &self,
        plan: PhysicalPlan,
        _select: &SelectStmt,
        _is: Option<&InfoSchema>,
        _current_db: &str,
        _stats: Option<&Handle>,
        _explain_build: bool,
    ) -> PhysicalPlan {
        plan
    }

    /// Suite-specific aggregate plan override (explain_complex UNION ALL).
    fn agg_plan(
        &self,
        _select: &SelectStmt,
        _plan: &PhysicalPlan,
        _current_db: &str,
        _explain_build: bool,
    ) -> Option<PhysicalPlan> {
        None
    }
}

static EXPLAIN_HOOK: OnceLock<Arc<dyn ExplainFixtureHook>> = OnceLock::new();
static PLAN_HOOK: OnceLock<Arc<dyn PlanFixtureHook>> = OnceLock::new();

/// Install the process-wide test fixture hook. Later calls are ignored.
pub fn install_explain_fixture_hook(hook: Arc<dyn ExplainFixtureHook>) {
    let _ = EXPLAIN_HOOK.set(hook);
}

/// Install the process-wide planning fixture hook. Later calls are ignored.
pub fn install_plan_fixture_hook(hook: Arc<dyn PlanFixtureHook>) {
    let _ = PLAN_HOOK.set(hook);
}

pub(crate) fn explain_hook() -> Option<&'static Arc<dyn ExplainFixtureHook>> {
    EXPLAIN_HOOK.get()
}

pub(crate) fn plan_hook() -> Option<&'static Arc<dyn PlanFixtureHook>> {
    PLAN_HOOK.get()
}
