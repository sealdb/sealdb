//! Cached prepared-plan entry (TiDB `plan_cache.go` `PlanCacheValue`, MVB).

use crate::core::explain::children_of;
use crate::core::physical_plans::PhysicalPlan;
use crate::core::plan_cache_param::ParamTypeSig;
use sealdb_parser::ast::{ByItem, ExprNode};
use sealdb_types::Datum;

/// TiDB `isPlanCacheable`: a plan whose estimated memory usage is larger than
/// `@@tidb_plan_cache_max_plan_size` never enters the prepared plan cache.
///
/// TiDB reports the plan through `PhysicalPlan.MemoryUsage()`:
///
/// ```text
/// if PlanCacheMaxPlanSize > 0 && pp.MemoryUsage() > PlanCacheMaxPlanSize
///     → "plan is too large(decided by the variable @@tidb_plan_cache_max_plan_size)"
/// ```
///
/// A SealDB plan is much more compact than TiDB's: expressions are shared AST
/// nodes, a reader keeps one copy of its pushed predicates, and folded
/// constants are neither duplicated into cop metadata nor hashed. Sizing the
/// Rust structures would therefore let statements into the cache that TiDB
/// rejects (a 30-arm `UNION ALL` of `space(2048)` filters stays far below 2MB
/// as raw Rust values). To keep the cacheability boundary at TiDB's statements
/// the estimate reproduces TiDB's accounting instead:
///
/// * every operator: a fixed struct + schema cost, plus its EXPLAIN info
///   strings and ranges (the serialized plan already carries those);
/// * every table/index reader: the cop `PlanPartInfo` twice (TiDB reports it
///   from both the reader and the scan below it) and the pushed predicate
///   twice (`PlanPartInfo.PruningConds` plus the cop filter);
/// * every expression node: a TiDB-sized `ScalarFunction` / `Column` /
///   `Constant` struct including its return type;
/// * a folded string constant: its bytes twice (the value plus the cached
///   expression hash code `Constant.hashcode`).
pub fn plan_memory_usage(plan: &PhysicalPlan) -> i64 {
    /// A physical operator's struct, schema, output names and stats pointers.
    const OPERATOR_COST: i64 = 2 * 1024;
    /// TiDB `emptyScalarFunctionSize` / `emptyColumnSize` / `emptyConstantSize`
    /// plus the expression's `FieldType`.
    const EXPRESSION_COST: i64 = 2 * 1024;
    /// `PhysPlanPartInfo` (columns, column names, pruning conditions) that
    /// TiDB counts once on the reader and once on the cop scan.
    const COP_PLAN_PART_INFO_COST: i64 = 4 * 1024;
    /// TiDB keeps a string constant's value and its cached hash code.
    const STRING_CONSTANT_COPIES: i64 = 2;

    fn expr_usage(expr: &ExprNode) -> i64 {
        match expr {
            ExprNode::Value(v) => match &v.datum {
                Datum::Bytes(bytes) => EXPRESSION_COST + STRING_CONSTANT_COPIES * bytes.len() as i64,
                Datum::Bit(bytes) => EXPRESSION_COST + STRING_CONSTANT_COPIES * bytes.len() as i64,
                _ => EXPRESSION_COST,
            },
            ExprNode::Column(_) => EXPRESSION_COST,
            ExprNode::Binary(b) => {
                EXPRESSION_COST + expr_usage(&b.left) + expr_usage(&b.right)
            }
            ExprNode::Unary(u) => EXPRESSION_COST + expr_usage(&u.expr),
            ExprNode::Func(f) => {
                EXPRESSION_COST
                    + f.args.iter().map(expr_usage).sum::<i64>()
                    + f.order_by.iter().map(|(e, _)| expr_usage(e)).sum::<i64>()
                    + f.separator.as_ref().map_or(0, |s| s.len() as i64)
            }
            ExprNode::Cast(c) => EXPRESSION_COST + expr_usage(&c.expr) + c.target.len() as i64,
            ExprNode::InList(i) => {
                EXPRESSION_COST
                    + expr_usage(&i.expr)
                    + i.list.iter().map(expr_usage).sum::<i64>()
            }
            ExprNode::Between(b) => {
                EXPRESSION_COST + expr_usage(&b.expr) + expr_usage(&b.low) + expr_usage(&b.high)
            }
            ExprNode::Like(l) => EXPRESSION_COST + expr_usage(&l.expr) + expr_usage(&l.pattern),
            ExprNode::IsNull(i) => EXPRESSION_COST + expr_usage(&i.expr),
            ExprNode::Case(c) => {
                EXPRESSION_COST
                    + c.operand.as_deref().map_or(0, expr_usage)
                    + c.when_then
                        .iter()
                        .map(|(w, t)| expr_usage(w) + expr_usage(t))
                        .sum::<i64>()
                    + c.else_expr.as_deref().map_or(0, expr_usage)
            }
            ExprNode::Row(r) => EXPRESSION_COST + r.exprs.iter().map(expr_usage).sum::<i64>(),
            ExprNode::Window(w) => {
                EXPRESSION_COST
                    + w.args.iter().map(expr_usage).sum::<i64>()
                    + w.spec.partition_by.iter().map(expr_usage).sum::<i64>()
                    + w.spec.order_by.iter().map(by_item_usage).sum::<i64>()
            }
            // Subquery nodes: TiDB's plan holds the rewritten join instead of
            // the expression, so only the node's own struct counts.
            ExprNode::Exists(_)
            | ExprNode::InSubquery(_)
            | ExprNode::ScalarSubquery(_)
            | ExprNode::QuantifiedCmp(_) => EXPRESSION_COST,
        }
    }

    fn by_item_usage(item: &ByItem) -> i64 {
        expr_usage(&item.expr)
    }

    /// Expressions stored on one operator. A pushed predicate is charged
    /// twice: TiDB keeps it in the cop `PlanPartInfo.PruningConds` *and* as
    /// the scan's filter (`PhysicalTableScan.filterCondition`).
    fn node_expression_usage(plan: &PhysicalPlan) -> i64 {
        let push = |e: &Option<ExprNode>| e.as_ref().map_or(0, |e| 2 * expr_usage(e));
        match plan {
            PhysicalPlan::TableReader { pushed, .. }
            | PhysicalPlan::IndexReader { pushed, .. }
            | PhysicalPlan::IndexLookUpReader { pushed, .. } => {
                COP_PLAN_PART_INFO_COST + push(pushed)
            }
            PhysicalPlan::IndexMerge {
                pushed,
                paths,
                probe_selection,
                ..
            } => {
                COP_PLAN_PART_INFO_COST
                    + push(pushed)
                    + probe_selection.as_ref().map_or(0, expr_usage)
                    + paths
                        .iter()
                        .map(|p| p.residual_selection.as_ref().map_or(0, expr_usage))
                        .sum::<i64>()
            }
            PhysicalPlan::Selection { filter, .. } => expr_usage(filter),
            PhysicalPlan::Apply { filter, .. } => expr_usage(filter),
            PhysicalPlan::HashJoin { on, .. } => expr_usage(on),
            PhysicalPlan::MergeJoin { on, .. } => expr_usage(on),
            PhysicalPlan::Distinct { fields, .. } => {
                fields.iter().map(expr_usage).sum::<i64>()
            }
            PhysicalPlan::NullAwareAntiJoin {
                keys, other_cond, ..
            } => {
                keys.iter()
                    .map(|(probe, build)| expr_usage(probe) + expr_usage(build))
                    .sum::<i64>()
                    + other_cond.as_ref().map_or(0, expr_usage)
            }
            PhysicalPlan::RowProjection { exprs, .. } => exprs.iter().map(expr_usage).sum(),
            _ => 0,
        }
    }

    // Operator structs are charged per node; the serialized plan contributes
    // the EXPLAIN info strings, ranges and table names the operator holds.
    let mut total = serde_json::to_string(plan).map_or(0, |json| json.len() as i64);
    let mut stack = vec![plan];
    while let Some(plan) = stack.pop() {
        total += OPERATOR_COST + node_expression_usage(plan);
        stack.extend(children_of(plan));
    }
    total
}

#[derive(Debug)]
pub struct PlanCacheValue {
    pub schema_ver: i64,
    pub plan: PhysicalPlan,
    /// Operator-tree layout of `plan` without values (see
    /// [`crate::core::explain::plan_cache_shape`]). A later EXECUTE that builds
    /// a plan with a different layout cannot reuse this cached plan.
    pub shape: String,
    /// `FieldType`s of the parameters this entry was built for. One cache key
    /// (bucket) holds one entry per compatible parameter signature, like TiDB's
    /// `pickFromBucket` (`checkTypesCompatibility4PC`).
    pub param_types: Vec<ParamTypeSig>,
}

impl PlanCacheValue {
    pub fn new(schema_ver: i64, plan: PhysicalPlan, param_types: Vec<ParamTypeSig>) -> Self {
        let shape = crate::core::explain::plan_cache_shape(&plan);
        Self {
            schema_ver,
            plan,
            shape,
            param_types,
        }
    }

    /// Returns the plan when `schema_ver` still matches.
    pub fn plan_if_valid(&self, schema_ver: i64) -> Option<PhysicalPlan> {
        if self.schema_ver == schema_ver {
            Some(self.plan.clone())
        } else {
            None
        }
    }

    /// Returns the plan's shape when `schema_ver` still matches.
    pub fn shape_if_valid(&self, schema_ver: i64) -> Option<&str> {
        (self.schema_ver == schema_ver).then_some(self.shape.as_str())
    }

    /// Whether this entry can answer parameters of `incoming` types.
    pub fn accepts(&self, incoming: &[ParamTypeSig]) -> bool {
        ParamTypeSig::all_compatible(&self.param_types, incoming)
    }
}
