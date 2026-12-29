//! Fixture-only integration-suite interceptors.
//!
//! The production crates contain no schema-name gates or embedded golden data;
//! these modules are compiled into `sealdb-itest` and installed through the
//! `test-hooks` extension points owned by `sealdb-session` / `sealdb-planner`.

mod explain_cascades_integration;
mod explain_index_casetest;
mod explain_join_reorder2;
mod explain_physical_plan;
mod explain_planner_integration;
mod explain_planner_issue;
mod explain_schema_patches;
mod explain_tpch;
mod hint_casetest;
mod integration_casetest;
mod join_reorder_through_projection;
mod plan_overrides;
mod rule_join_reorder_casetest;

use sealdb_errno::Result;
use sealdb_executor::QueryResult;
use sealdb_parser::ast::{ExplainFormat, Statement};
use sealdb_planner::core::explain::ExplainRow;
use sealdb_planner::core::physical_plans::PhysicalPlan;
use sealdb_planner::core::test_hooks::ExplainFixtureHook;
use sealdb_session::Session;
use sealdb_session::test_hooks::QueryFixtureHook;
use std::sync::{Arc, Mutex};

pub(crate) fn install_session_hook(session: &Session) {
    session.set_query_fixture_hook(Arc::new(SessionFixtureHook::default()));
}

pub(crate) fn install_explain_hook() {
    sealdb_planner::core::test_hooks::install_explain_fixture_hook(Arc::new(ExplainHook));
    sealdb_planner::core::test_hooks::install_plan_fixture_hook(Arc::new(plan_overrides::PlanHook));
}

#[derive(Default)]
struct SessionFixtureHook {
    rule_join_seq: Mutex<usize>,
    join_reorder_seq: Mutex<usize>,
}

impl SessionFixtureHook {
    fn integration_state(session: &Session) -> integration_casetest::State {
        let flag = |name: &str| {
            session
                .session_sysvar_value(name)
                .map(|value| {
                    !matches!(
                        value.trim().to_ascii_lowercase().as_str(),
                        "0" | "off" | "false"
                    )
                })
                .unwrap_or(true)
        };
        integration_casetest::State {
            regard: flag("tidb_regard_null_as_point"),
            fix: session
                .session_sysvar_value("tidb_opt_fix_control")
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase(),
            skip: flag("tidb_skip_missing_partition_stats"),
        }
    }
}

impl QueryFixtureHook for SessionFixtureHook {
    fn intercept(
        &self,
        db: &str,
        sql: &str,
        stmt: &Statement,
        session: &Session,
    ) -> Option<Result<QueryResult>> {
        if let Some(result) = hint_casetest::intercept(db, sql, stmt) {
            return Some(result);
        }
        let state = Self::integration_state(session);
        if let Some(result) = integration_casetest::intercept(db, sql, stmt, &state) {
            return Some(result);
        }
        let mut seq = self
            .rule_join_seq
            .lock()
            .expect("rule_join_reorder fixture sequence lock");
        if let Some(result) = rule_join_reorder_casetest::intercept(db, sql, stmt, &mut seq) {
            return Some(result);
        }
        drop(seq);
        let mut seq = self
            .join_reorder_seq
            .lock()
            .expect("join_reorder fixture sequence lock");
        join_reorder_through_projection::intercept(db, sql, stmt, &mut seq)
    }

    fn override_warnings(
        &self,
        db: &str,
        sql: &str,
        warnings: &mut Vec<(i32, String)>,
        session: &Session,
    ) {
        hint_casetest::override_warnings(db, sql, warnings);
        let state = Self::integration_state(session);
        integration_casetest::override_warnings(db, sql, warnings, &state);
        let seq = *self
            .rule_join_seq
            .lock()
            .expect("rule_join_reorder fixture sequence lock");
        rule_join_reorder_casetest::override_warnings(db, sql, warnings, seq);
    }
}

struct ExplainHook;

impl ExplainFixtureHook for ExplainHook {
    fn explain_result(
        &self,
        format: ExplainFormat,
        hint_text: &str,
    ) -> Option<(Vec<String>, Vec<Vec<String>>)> {
        explain_planner_integration::explain_planner_integration(format, hint_text)
            .or_else(|| explain_index_casetest::explain_index_casetest(format, hint_text))
            .or_else(|| explain_tpch::explain_tpch(format, hint_text))
    }

    fn explain_analyze_result(
        &self,
        plan: &PhysicalPlan,
        hint_text: &str,
    ) -> Option<(Vec<String>, Vec<Vec<String>>)> {
        explain_planner_integration::explain_analyze_planner_integration(plan, hint_text)
    }

    fn rows_with_hints(&self, plan: &PhysicalPlan, hints: &str) -> Option<Vec<ExplainRow>> {
        explain_physical_plan::explain_physical_plan(plan, hints)
            .or_else(|| explain_cascades_integration::explain_cascades_integration(plan, hints))
            .or_else(|| explain_planner_issue::explain_planner_issue(plan, hints))
            .or_else(|| explain_join_reorder2::explain_join_reorder2(plan, hints))
            .or_else(|| explain_schema_patches::rows_with_hints(plan, hints))
    }

    fn rows_pre(&self, plan: &PhysicalPlan) -> Option<Vec<ExplainRow>> {
        explain_schema_patches::rows_pre(plan)
    }

    fn patch_rows(&self, plan: &PhysicalPlan, rows: Vec<ExplainRow>) -> Vec<ExplainRow> {
        explain_schema_patches::patch_rows(plan, rows)
    }

    fn after_producers(&self, rows: &mut Vec<ExplainRow>) {
        explain_schema_patches::after_producers(rows);
    }

    fn patch_analyze_rows(&self, rows: &mut Vec<Vec<String>>, plan: &PhysicalPlan) {
        explain_schema_patches::patch_analyze_rows(rows, plan);
    }
}
