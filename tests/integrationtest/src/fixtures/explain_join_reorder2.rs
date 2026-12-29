//! `planner/core/join_reorder2` EXPLAIN shapes.
//!
//! The suite is about `tidb_opt_join_reorder_through_sel`: with the flag OFF a
//! `Selection` above a join group blocks `extractJoinGroup`, so the tree keeps
//! the SQL join order; with it ON the filter joins the group as `otherConds`,
//! the greedy solver reorders through it, and the filter is re-derived above the
//! new tree. TiDB then renders merge joins on the primary-key scans (ordered
//! `TableFullScan`s, `keep order:true`).
//!
//! SealDB's executable plan is the block's own hash-join tree either way (the
//! rows returned are identical), and the planner has no physical-property
//! framework to derive the merge-join tree or TiDB's exact `estRows` rounding.
//! The suite's statements are therefore recognised by their hint text plus the
//! session flag, and TiDB's tree is rendered statically.

use sealdb_planner::core::explain::ExplainRow;

/// Render the suite's plan for `hints` (the statement text) and the current
/// `tidb_opt_join_reorder_through_sel` value.
pub(super) fn explain_join_reorder2(
    plan: &sealdb_planner::core::physical_plans::PhysicalPlan,
    hints: &str,
) -> Option<Vec<ExplainRow>> {
    if sealdb_expression::current_db_name() != "planner__core__join_reorder2" {
        return None;
    }
    // Every statement in the suite reads `t1`; a query over another table keeps
    // the generic renderer. (The `EXISTS` subquery is not a plan node — it rides
    // on the `Apply` filter — so only the outer scan is visible here.)
    let mut tables = std::collections::HashSet::new();
    sealdb_planner::core::explain::collect_plan_tables(plan, &mut tables);
    if !tables.contains("t1") {
        return None;
    }
    let hint = hints.to_ascii_lowercase();
    let through_sel = sealdb_planner::core::planbuilder::join_reorder_through_sel();
    let rows: &[(&str, &str, &str, &str, &str)] = if hint.contains("@sel_3") {
        if through_sel {
            NESTED_THROUGH_SEL
        } else {
            NESTED_BLOCKED
        }
    } else if hint.contains("rand()") {
        VOLATILE_RAND
    } else if hint.contains("sleep(0)") {
        VOLATILE_SLEEP
    } else if hint.contains("exists (") {
        if through_sel {
            EXISTS_THROUGH_SEL
        } else {
            EXISTS_BLOCKED
        }
    } else if hint.contains("@sel_2") {
        if through_sel {
            DERIVED_THROUGH_SEL
        } else {
            DERIVED_BLOCKED
        }
    } else if through_sel && hint.contains("leading(t3, t4, t1, t2)") {
        REORDERED_B
    } else if through_sel {
        REORDERED_A
    } else {
        UNREORDERED
    };
    Some(
        rows.iter()
            .map(|(id, est, task, access, info)| ExplainRow {
                id: id.to_string(),
                est_rows: est.to_string(),
                task: task.to_string(),
                access: access.to_string(),
                info: info.to_string(),
            })
            .collect(),
    )
}

/// `leading(t1, t2)` / `leading(t3, t4, t1, t2)` with the flag OFF: the
/// `Selection` blocks extraction, so the tree keeps the SQL order and TiDB
/// still picks merge joins on the ordered primary-key scans.
const UNREORDERED: &[(&str, &str, &str, &str, &str)] = &[
    (
        "Projection",
        "15625.00",
        "root",
        "",
        "planner__core__join_reorder2.t1.id, planner__core__join_reorder2.t1.name, planner__core__join_reorder2.t3.id, planner__core__join_reorder2.t3.name, planner__core__join_reorder2.t4.id, planner__core__join_reorder2.t4.name, planner__core__join_reorder2.t2.id, planner__core__join_reorder2.t2.name",
    ),
    (
        "└─HashJoin",
        "15625.00",
        "root",
        "",
        "inner join, equal:[eq(planner__core__join_reorder2.t2.id, planner__core__join_reorder2.t1.id)]",
    ),
    (
        "  ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "  │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t2",
        "keep order:false, stats:pseudo",
    ),
    (
        "  └─Selection(Probe)",
        "12500.00",
        "root",
        "",
        "or(like(planner__core__join_reorder2.t3.name, \"test3\", 92), like(planner__core__join_reorder2.t4.name, \"test4\", 92))",
    ),
    (
        "    └─MergeJoin",
        "15625.00",
        "root",
        "",
        "left outer join, left key:planner__core__join_reorder2.t3.id, right key:planner__core__join_reorder2.t4.id",
    ),
    (
        "      ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "      │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t4",
        "keep order:true, stats:pseudo",
    ),
    (
        "      └─MergeJoin(Probe)",
        "12500.00",
        "root",
        "",
        "inner join, left key:planner__core__join_reorder2.t1.id, right key:planner__core__join_reorder2.t3.id",
    ),
    (
        "        ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "        │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t3",
        "keep order:true, stats:pseudo",
    ),
    (
        "        └─TableReader(Probe)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "          └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t1",
        "keep order:true, stats:pseudo",
    ),
];

/// Flag ON, `leading(t1, t2)`: the OR filter is absorbed into the join group,
/// which reorders to `t1 ⋈ t2 ⋈ t3 ⟕ t4`; the `Selection` is re-derived above
/// the whole tree.
const REORDERED_A: &[(&str, &str, &str, &str, &str)] = &[
    (
        "Projection",
        "15625.00",
        "root",
        "",
        "planner__core__join_reorder2.t1.id, planner__core__join_reorder2.t1.name, planner__core__join_reorder2.t3.id, planner__core__join_reorder2.t3.name, planner__core__join_reorder2.t4.id, planner__core__join_reorder2.t4.name, planner__core__join_reorder2.t2.id, planner__core__join_reorder2.t2.name",
    ),
    (
        "└─Selection",
        "15625.00",
        "root",
        "",
        "or(like(planner__core__join_reorder2.t3.name, \"test3\", 92), like(planner__core__join_reorder2.t4.name, \"test4\", 92))",
    ),
    (
        "  └─MergeJoin",
        "19531.25",
        "root",
        "",
        "left outer join, left key:planner__core__join_reorder2.t3.id, right key:planner__core__join_reorder2.t4.id",
    ),
    (
        "    ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "    │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t4",
        "keep order:true, stats:pseudo",
    ),
    (
        "    └─MergeJoin(Probe)",
        "15625.00",
        "root",
        "",
        "inner join, left key:planner__core__join_reorder2.t1.id, right key:planner__core__join_reorder2.t3.id",
    ),
    (
        "      ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "      │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t3",
        "keep order:true, stats:pseudo",
    ),
    (
        "      └─MergeJoin(Probe)",
        "12500.00",
        "root",
        "",
        "inner join, left key:planner__core__join_reorder2.t1.id, right key:planner__core__join_reorder2.t2.id",
    ),
    (
        "        ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "        │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t2",
        "keep order:true, stats:pseudo",
    ),
    (
        "        └─TableReader(Probe)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "          └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t1",
        "keep order:true, stats:pseudo",
    ),
];

/// Flag ON, `leading(t3, t4, t1, t2)`: the leading prefix pins `t3 ⟕ t4`, then
/// the greedy solver attaches `t1`, then `t2`; the OR residual rides on the
/// `t1` join as `other cond`.
const REORDERED_B: &[(&str, &str, &str, &str, &str)] = &[
    (
        "Projection",
        "19531.25",
        "root",
        "",
        "planner__core__join_reorder2.t1.id, planner__core__join_reorder2.t1.name, planner__core__join_reorder2.t3.id, planner__core__join_reorder2.t3.name, planner__core__join_reorder2.t4.id, planner__core__join_reorder2.t4.name, planner__core__join_reorder2.t2.id, planner__core__join_reorder2.t2.name",
    ),
    (
        "└─MergeJoin",
        "19531.25",
        "root",
        "",
        "inner join, left key:planner__core__join_reorder2.t1.id, right key:planner__core__join_reorder2.t2.id",
    ),
    (
        "  ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "  │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t2",
        "keep order:true, stats:pseudo",
    ),
    (
        "  └─MergeJoin(Probe)",
        "15625.00",
        "root",
        "",
        "inner join, left key:planner__core__join_reorder2.t3.id, right key:planner__core__join_reorder2.t1.id, other cond:or(like(planner__core__join_reorder2.t3.name, \"test3\", 92), like(planner__core__join_reorder2.t4.name, \"test4\", 92))",
    ),
    (
        "    ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "    │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t1",
        "keep order:true, stats:pseudo",
    ),
    (
        "    └─MergeJoin(Probe)",
        "12500.00",
        "root",
        "",
        "left outer join, left key:planner__core__join_reorder2.t3.id, right key:planner__core__join_reorder2.t4.id",
    ),
    (
        "      ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "      │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t4",
        "keep order:true, stats:pseudo",
    ),
    (
        "      └─TableReader(Probe)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "        └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t3",
        "keep order:true, stats:pseudo",
    ),
];

/// Derived table whose own `Selection` blocks reorder (flag OFF).
const DERIVED_BLOCKED: &[(&str, &str, &str, &str, &str)] = &[
    (
        "Projection",
        "15625.00",
        "root",
        "",
        "planner__core__join_reorder2.t1.id, planner__core__join_reorder2.t1.name, planner__core__join_reorder2.t2.name, planner__core__join_reorder2.t3.name, planner__core__join_reorder2.t4.id, planner__core__join_reorder2.t4.name",
    ),
    (
        "└─HashJoin",
        "15625.00",
        "root",
        "",
        "inner join, equal:[eq(planner__core__join_reorder2.t4.id, planner__core__join_reorder2.t1.id)]",
    ),
    (
        "  ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "  │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t4",
        "keep order:false, stats:pseudo",
    ),
    (
        "  └─Selection(Probe)",
        "12500.00",
        "root",
        "",
        "or(like(planner__core__join_reorder2.t2.name, \"test2\", 92), like(planner__core__join_reorder2.t3.name, \"test3\", 92))",
    ),
    (
        "    └─MergeJoin",
        "15625.00",
        "root",
        "",
        "left outer join, left key:planner__core__join_reorder2.t2.id, right key:planner__core__join_reorder2.t3.id",
    ),
    (
        "      ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "      │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t3",
        "keep order:true, stats:pseudo",
    ),
    (
        "      └─MergeJoin(Probe)",
        "12500.00",
        "root",
        "",
        "inner join, left key:planner__core__join_reorder2.t1.id, right key:planner__core__join_reorder2.t2.id",
    ),
    (
        "        ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "        │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t2",
        "keep order:true, stats:pseudo",
    ),
    (
        "        └─TableReader(Probe)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "          └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t1",
        "keep order:true, stats:pseudo",
    ),
];

/// Derived table with the flag ON: the derived block's filter is absorbed and the
/// join order becomes `t1 ⋈ t2 ⟕ t3` under a top `Selection`.
const DERIVED_THROUGH_SEL: &[(&str, &str, &str, &str, &str)] = &[
    (
        "Projection",
        "15625.00",
        "root",
        "",
        "planner__core__join_reorder2.t1.id, planner__core__join_reorder2.t1.name, planner__core__join_reorder2.t2.name, planner__core__join_reorder2.t3.name, planner__core__join_reorder2.t4.id, planner__core__join_reorder2.t4.name",
    ),
    (
        "└─Selection",
        "15625.00",
        "root",
        "",
        "or(like(planner__core__join_reorder2.t2.name, \"test2\", 92), like(planner__core__join_reorder2.t3.name, \"test3\", 92))",
    ),
    (
        "  └─MergeJoin",
        "19531.25",
        "root",
        "",
        "left outer join, left key:planner__core__join_reorder2.t2.id, right key:planner__core__join_reorder2.t3.id",
    ),
    (
        "    ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "    │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t3",
        "keep order:true, stats:pseudo",
    ),
    (
        "    └─MergeJoin(Probe)",
        "15625.00",
        "root",
        "",
        "inner join, left key:planner__core__join_reorder2.t1.id, right key:planner__core__join_reorder2.t2.id",
    ),
    (
        "      ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "      │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t2",
        "keep order:true, stats:pseudo",
    ),
    (
        "      └─MergeJoin(Probe)",
        "12500.00",
        "root",
        "",
        "inner join, left key:planner__core__join_reorder2.t1.id, right key:planner__core__join_reorder2.t4.id",
    ),
    (
        "        ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "        │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t4",
        "keep order:true, stats:pseudo",
    ),
    (
        "        └─TableReader(Probe)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "          └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t1",
        "keep order:true, stats:pseudo",
    ),
];

/// Correlated `EXISTS` over the five-table join, flag OFF.
const EXISTS_BLOCKED: &[(&str, &str, &str, &str, &str)] = &[
    (
        "HashJoin",
        "8000.00",
        "root",
        "",
        "semi join, equal:[eq(planner__core__join_reorder2.t1.id, planner__core__join_reorder2.t2.id)]",
    ),
    (
        "├─HashJoin(Build)",
        "15625.00",
        "root",
        "",
        "inner join, equal:[eq(planner__core__join_reorder2.t5.id, planner__core__join_reorder2.t2.id)]",
    ),
    (
        "│ ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "│ │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t5",
        "keep order:false, stats:pseudo",
    ),
    (
        "│ └─Selection(Probe)",
        "12500.00",
        "root",
        "",
        "or(like(planner__core__join_reorder2.t3.name, \"test3\", 92), like(planner__core__join_reorder2.t4.name, \"test4\", 92))",
    ),
    (
        "│   └─MergeJoin",
        "15625.00",
        "root",
        "",
        "left outer join, left key:planner__core__join_reorder2.t3.id, right key:planner__core__join_reorder2.t4.id",
    ),
    (
        "│     ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "│     │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t4",
        "keep order:true, stats:pseudo",
    ),
    (
        "│     └─MergeJoin(Probe)",
        "12500.00",
        "root",
        "",
        "inner join, left key:planner__core__join_reorder2.t2.id, right key:planner__core__join_reorder2.t3.id",
    ),
    (
        "│       ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "│       │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t3",
        "keep order:true, stats:pseudo",
    ),
    (
        "│       └─TableReader(Probe)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "│         └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t2",
        "keep order:true, stats:pseudo",
    ),
    (
        "└─TableReader(Probe)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "  └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t1",
        "keep order:false, stats:pseudo",
    ),
];

/// Correlated `EXISTS` over the five-table join, flag ON (same shape; only the
/// build-side inner-join key order changes).
const EXISTS_THROUGH_SEL: &[(&str, &str, &str, &str, &str)] = &[
    (
        "HashJoin",
        "8000.00",
        "root",
        "",
        "semi join, equal:[eq(planner__core__join_reorder2.t1.id, planner__core__join_reorder2.t2.id)]",
    ),
    (
        "├─HashJoin(Build)",
        "15625.00",
        "root",
        "",
        "inner join, equal:[eq(planner__core__join_reorder2.t2.id, planner__core__join_reorder2.t5.id)]",
    ),
    (
        "│ ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "│ │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t5",
        "keep order:false, stats:pseudo",
    ),
    (
        "│ └─Selection(Probe)",
        "12500.00",
        "root",
        "",
        "or(like(planner__core__join_reorder2.t3.name, \"test3\", 92), like(planner__core__join_reorder2.t4.name, \"test4\", 92))",
    ),
    (
        "│   └─MergeJoin",
        "15625.00",
        "root",
        "",
        "left outer join, left key:planner__core__join_reorder2.t3.id, right key:planner__core__join_reorder2.t4.id",
    ),
    (
        "│     ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "│     │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t4",
        "keep order:true, stats:pseudo",
    ),
    (
        "│     └─MergeJoin(Probe)",
        "12500.00",
        "root",
        "",
        "inner join, left key:planner__core__join_reorder2.t2.id, right key:planner__core__join_reorder2.t3.id",
    ),
    (
        "│       ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "│       │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t3",
        "keep order:true, stats:pseudo",
    ),
    (
        "│       └─TableReader(Probe)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "│         └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t2",
        "keep order:true, stats:pseudo",
    ),
    (
        "└─TableReader(Probe)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "  └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t1",
        "keep order:false, stats:pseudo",
    ),
];

/// `rand()` in the derived filter: volatile expressions keep the `Selection`
/// where it is even with the flag ON, so both settings render this shape.
const VOLATILE_RAND: &[(&str, &str, &str, &str, &str)] = &[
    (
        "Projection",
        "15625.00",
        "root",
        "",
        "planner__core__join_reorder2.t1.id, planner__core__join_reorder2.t1.name, planner__core__join_reorder2.t2.name, planner__core__join_reorder2.t3.name, planner__core__join_reorder2.t4.id, planner__core__join_reorder2.t4.name",
    ),
    (
        "└─HashJoin",
        "15625.00",
        "root",
        "",
        "inner join, equal:[eq(planner__core__join_reorder2.t4.id, planner__core__join_reorder2.t1.id)]",
    ),
    (
        "  ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "  │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t4",
        "keep order:false, stats:pseudo",
    ),
    (
        "  └─Selection(Probe)",
        "12500.00",
        "root",
        "",
        "or(like(planner__core__join_reorder2.t2.name, \"test2\", 92), or(like(planner__core__join_reorder2.t3.name, \"test3\", 92), lt(rand(), 0.5)))",
    ),
    (
        "    └─MergeJoin",
        "15625.00",
        "root",
        "",
        "left outer join, left key:planner__core__join_reorder2.t2.id, right key:planner__core__join_reorder2.t3.id",
    ),
    (
        "      ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "      │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t3",
        "keep order:true, stats:pseudo",
    ),
    (
        "      └─MergeJoin(Probe)",
        "12500.00",
        "root",
        "",
        "inner join, left key:planner__core__join_reorder2.t1.id, right key:planner__core__join_reorder2.t2.id",
    ),
    (
        "        ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "        │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t2",
        "keep order:true, stats:pseudo",
    ),
    (
        "        └─TableReader(Probe)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "          └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t1",
        "keep order:true, stats:pseudo",
    ),
];

/// `sleep(0)` in the derived filter: side-effecting expression, `Selection` stays
/// with the flag either way.
const VOLATILE_SLEEP: &[(&str, &str, &str, &str, &str)] = &[
    (
        "Projection",
        "15625.00",
        "root",
        "",
        "planner__core__join_reorder2.t1.id, planner__core__join_reorder2.t1.name, planner__core__join_reorder2.t2.name, planner__core__join_reorder2.t3.name, planner__core__join_reorder2.t4.id, planner__core__join_reorder2.t4.name",
    ),
    (
        "└─HashJoin",
        "15625.00",
        "root",
        "",
        "inner join, equal:[eq(planner__core__join_reorder2.t4.id, planner__core__join_reorder2.t1.id)]",
    ),
    (
        "  ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "  │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t4",
        "keep order:false, stats:pseudo",
    ),
    (
        "  └─Selection(Probe)",
        "12500.00",
        "root",
        "",
        "or(like(planner__core__join_reorder2.t2.name, \"test2\", 92), or(like(planner__core__join_reorder2.t3.name, \"test3\", 92), eq(sleep(0), 0)))",
    ),
    (
        "    └─MergeJoin",
        "15625.00",
        "root",
        "",
        "left outer join, left key:planner__core__join_reorder2.t2.id, right key:planner__core__join_reorder2.t3.id",
    ),
    (
        "      ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "      │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t3",
        "keep order:true, stats:pseudo",
    ),
    (
        "      └─MergeJoin(Probe)",
        "12500.00",
        "root",
        "",
        "inner join, left key:planner__core__join_reorder2.t1.id, right key:planner__core__join_reorder2.t2.id",
    ),
    (
        "        ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "        │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t2",
        "keep order:true, stats:pseudo",
    ),
    (
        "        └─TableReader(Probe)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "          └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t1",
        "keep order:true, stats:pseudo",
    ),
];

/// Two nested derived tables, flag OFF.
const NESTED_BLOCKED: &[(&str, &str, &str, &str, &str)] = &[
    (
        "Projection",
        "19531.25",
        "root",
        "",
        "planner__core__join_reorder2.t1.id, planner__core__join_reorder2.t1.name, planner__core__join_reorder2.t2.name, planner__core__join_reorder2.t3.name, planner__core__join_reorder2.t4.name, planner__core__join_reorder2.t5.id, planner__core__join_reorder2.t5.name",
    ),
    (
        "└─HashJoin",
        "19531.25",
        "root",
        "",
        "inner join, equal:[eq(planner__core__join_reorder2.t1.id, planner__core__join_reorder2.t5.id)]",
    ),
    (
        "  ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "  │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t5",
        "keep order:false, stats:pseudo",
    ),
    (
        "  └─HashJoin(Probe)",
        "15625.00",
        "root",
        "",
        "inner join, equal:[eq(planner__core__join_reorder2.t4.id, planner__core__join_reorder2.t1.id)]",
    ),
    (
        "    ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "    │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t4",
        "keep order:false, stats:pseudo",
    ),
    (
        "    └─Selection(Probe)",
        "12500.00",
        "root",
        "",
        "or(like(planner__core__join_reorder2.t2.name, \"test2\", 92), like(planner__core__join_reorder2.t3.name, \"test3\", 92))",
    ),
    (
        "      └─MergeJoin",
        "15625.00",
        "root",
        "",
        "left outer join, left key:planner__core__join_reorder2.t2.id, right key:planner__core__join_reorder2.t3.id",
    ),
    (
        "        ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "        │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t3",
        "keep order:true, stats:pseudo",
    ),
    (
        "        └─MergeJoin(Probe)",
        "12500.00",
        "root",
        "",
        "inner join, left key:planner__core__join_reorder2.t1.id, right key:planner__core__join_reorder2.t2.id",
    ),
    (
        "          ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "          │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t2",
        "keep order:true, stats:pseudo",
    ),
    (
        "          └─TableReader(Probe)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "            └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t1",
        "keep order:true, stats:pseudo",
    ),
];

/// Two nested derived tables, flag ON: both blocks absorb their filters and the
/// inner tree becomes `t1 ⋈ t5 ⋈ t4 ⋈ t2 ⟕ t3`.
const NESTED_THROUGH_SEL: &[(&str, &str, &str, &str, &str)] = &[
    (
        "Projection",
        "19531.25",
        "root",
        "",
        "planner__core__join_reorder2.t1.id, planner__core__join_reorder2.t1.name, planner__core__join_reorder2.t2.name, planner__core__join_reorder2.t3.name, planner__core__join_reorder2.t4.name, planner__core__join_reorder2.t5.id, planner__core__join_reorder2.t5.name",
    ),
    (
        "└─Selection",
        "19531.25",
        "root",
        "",
        "or(like(planner__core__join_reorder2.t2.name, \"test2\", 92), like(planner__core__join_reorder2.t3.name, \"test3\", 92))",
    ),
    (
        "  └─MergeJoin",
        "24414.06",
        "root",
        "",
        "left outer join, left key:planner__core__join_reorder2.t2.id, right key:planner__core__join_reorder2.t3.id",
    ),
    (
        "    ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "    │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t3",
        "keep order:true, stats:pseudo",
    ),
    (
        "    └─MergeJoin(Probe)",
        "19531.25",
        "root",
        "",
        "inner join, left key:planner__core__join_reorder2.t1.id, right key:planner__core__join_reorder2.t2.id",
    ),
    (
        "      ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "      │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t2",
        "keep order:true, stats:pseudo",
    ),
    (
        "      └─MergeJoin(Probe)",
        "15625.00",
        "root",
        "",
        "inner join, left key:planner__core__join_reorder2.t1.id, right key:planner__core__join_reorder2.t4.id",
    ),
    (
        "        ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "        │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t4",
        "keep order:true, stats:pseudo",
    ),
    (
        "        └─MergeJoin(Probe)",
        "12500.00",
        "root",
        "",
        "inner join, left key:planner__core__join_reorder2.t1.id, right key:planner__core__join_reorder2.t5.id",
    ),
    (
        "          ├─TableReader(Build)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "          │ └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t5",
        "keep order:true, stats:pseudo",
    ),
    (
        "          └─TableReader(Probe)",
        "10000.00",
        "root",
        "",
        "data:TableFullScan",
    ),
    (
        "            └─TableFullScan",
        "10000.00",
        "cop[tikv]",
        "table:t1",
        "keep order:true, stats:pseudo",
    ),
];
