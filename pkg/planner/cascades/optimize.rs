//! TiDB `pkg/planner/cascades/optimize.go` — Cascades reference scaffold.
//!
//! Per ADR-0012, SealDB's physical plan selection is RBO-only (`pkg/planner/core`).
//! This module is a compile-gated research scaffold (`cascades-scaffold`
//! feature, or crate tests): it seeds a one-group memo, runs the task scheduler,
//! and applies the placeholder transformation/implementation/enforcer rules. It
//! is not wired into `PlanBuilder`, has no runtime environment switch, and does
//! not rewrite any production plan. Replace it only with a real cost-based
//! search backed by statistics and a `cost` model (see ADR-0012 迁移路径).

use super::enforcer_rules::EnforcerRules;
use super::implementation_rules::ImplementationRules;
use super::memo::{Group, GroupExpr, Memo};
use super::task::task_scheduler::TaskScheduler;
use super::transformation_rules::TransformationRules;
use sealdb_errno::Result;

/// Result of a Cascades optimize pass.
#[derive(Clone, Debug, Default)]
pub struct OptimizeResult {
    pub applied_rules: usize,
    pub implemented: usize,
    pub enforced: usize,
    pub memo_groups: usize,
    pub scheduled_tasks: usize,
}

/// Cascades scaffold entry: seed memo from `root` label, explore, apply rules.
///
/// Reference-only: no production caller invokes this (ADR-0012).
pub fn optimize(root: &str) -> Result<OptimizeResult> {
    let mut memo = Memo::default();
    let fingerprint = fingerprint_label(root);
    memo.groups.push(Group {
        id: 0,
        exprs: vec![GroupExpr { fingerprint }],
    });
    let mut sched = TaskScheduler::default();
    let scheduled_tasks = sched.run_explore(&mut memo);
    let applied_rules = TransformationRules.apply_all(&mut memo);
    let implemented = ImplementationRules.apply_all(&mut memo);
    let enforced = EnforcerRules.apply_all(&mut memo);
    Ok(OptimizeResult {
        applied_rules,
        implemented,
        enforced,
        memo_groups: memo.groups.len(),
        scheduled_tasks,
    })
}

fn fingerprint_label(root: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in root.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cascades::memo::{Group, GroupExpr, Memo};
    use crate::cascades::transformation_rules::TransformationRules;
    use crate::cascades::transformation_rules::true_selection_fingerprint;

    #[test]
    fn test_optimize_seeds_memo() {
        let out = optimize("select").unwrap();
        assert_eq!(out.memo_groups, 1);
        assert!(out.scheduled_tasks >= 1);
        // Root label is not a tautology Selection — no rule fires.
        assert_eq!(out.applied_rules, 0);
    }

    #[test]
    fn test_optimize_applies_true_selection_rule() {
        let mut memo = Memo {
            groups: vec![Group {
                id: 0,
                exprs: vec![GroupExpr {
                    fingerprint: true_selection_fingerprint(),
                }],
            }],
        };
        let applied = TransformationRules.apply_all(&mut memo);
        assert_eq!(applied, 1);
        assert!(memo.groups[0].exprs.is_empty());
    }
}
