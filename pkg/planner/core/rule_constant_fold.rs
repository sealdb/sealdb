//! Constant folding (TiDB `expression.FoldConstant` / `foldConstant`).
//!
//! TiDB evaluates deterministic sub-expressions at plan time, so the plan and
//! its `EXPLAIN` output never carry a literal-only function call:
//!
//! ```text
//! SELECT ifnull(NULL, c1) FROM t  ->  Projection c1
//! SELECT if(10, c1, c2) FROM t    ->  Projection c1
//! SELECT * FROM t WHERE 1 = 1     ->  TableReader (no Selection)
//! ```
//!
//! The rewriting runs bottom-up and only replaces a node when evaluation
//! succeeds, so runtime-only errors keep their original timing.

use sealdb_expression::{eval_expr, truthy};
use sealdb_infoschema::InfoSchema;
use sealdb_parser::ast::expressions::ValueExpr;
use sealdb_parser::ast::{ExprNode, SelectStmt};
use sealdb_types::Datum;

/// Functions whose result depends on session state, time or randomness;
/// TiDB keeps them unfolded in the plan (`now()` must stay `now()`).
fn is_volatile_func(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "rand"
            | "random"
            | "now"
            | "current_timestamp"
            | "utc_timestamp"
            | "sysdate"
            | "curdate"
            | "curtime"
            | "current_date"
            | "current_time"
            | "localtime"
            | "localtimestamp"
            | "unix_timestamp"
            | "uuid"
            | "uuid_short"
            | "sleep"
            | "last_insert_id"
            | "connection_id"
            | "database"
            | "schema"
            | "user"
            | "current_user"
            | "session_user"
            | "system_user"
            | "current_role"
            | "current_resource_group"
            | "version"
            | "found_rows"
            | "row_count"
            | "get_lock"
            | "release_lock"
            | "default"
            | "values"
            // `@v := expr` / eval-time `@v` read: the read must see the row's
            // own assignment, so folding would double the side effect.
            | "__sealdb_assign"
            | "__sealdb_getvar"
            // `expr COLLATE name`: the wrapper is collation metadata that
            // pruning, statistics and the coprocessor filter read; folding it
            // into a plain literal would silently fall back to the column's
            // collation.
            | "__collate"
            | "__convert_using"
            // `_utf8mb4'…'` introducer carries literal collation metadata.
            | "__utf8mb4_literal"
            // Other charset introducers (`_ascii'…'`, `_latin1'…'`).
            | "__charset_literal"
    )
}

/// Aggregate / window names never fold even when their arguments are literal
/// (`count(1)` is computed over rows, not over the literal).
fn is_aggregate_func(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "count"
            | "sum"
            | "avg"
            | "min"
            | "max"
            | "group_concat"
            | "bit_and"
            | "bit_or"
            | "bit_xor"
            | "std"
            | "stddev"
            | "stddev_pop"
            | "stddev_samp"
            | "var_pop"
            | "var_samp"
            | "variance"
            | "json_arrayagg"
            | "json_objectagg"
            | "firstrow"
    )
}

/// `true` when every leaf of `expr` is a literal and no function is volatile /
/// aggregate. Subqueries are never constant.
fn is_constant(expr: &ExprNode) -> bool {
    match expr {
        ExprNode::Value(_) => true,
        ExprNode::Column(_) => false,
        ExprNode::Binary(b) => is_constant(&b.left) && is_constant(&b.right),
        ExprNode::Unary(u) => is_constant(&u.expr),
        ExprNode::Func(f) => {
            // An `INTERVAL 'XXX' unit` amount has no numeric prefix: keep it
            // unfolded so an INSERT under strict mode raises 1292 at execution
            // instead of folding the warning away at plan time.
            if f.name.eq_ignore_ascii_case("__sealdb_interval")
                && let Some(ExprNode::Value(v)) = f.args.first()
                && let Datum::Bytes(bytes) = &v.datum
                && !bytes.iter().any(u8::is_ascii_digit)
            {
                return false;
            }
            !f.distinct
                && !is_volatile_func(&f.name)
                && !is_aggregate_func(&f.name)
                && f.args.iter().all(is_constant)
        }
        ExprNode::Cast(c) => {
            // Keep string-to-temporal casts unfolded under strict DML: an
            // invalid value must raise 1292 while INSERT/UPDATE evaluates it
            // (with the DML context active), not fold to a warning+NULL at plan
            // time. Plain SELECT still yields NULL + warning at execution.
            let target = c.target.to_ascii_lowercase();
            let temporal = target == "time"
                || target.starts_with("time(")
                || target == "date"
                || target.starts_with("date(")
                || target == "datetime"
                || target.starts_with("datetime(")
                || target == "timestamp"
                || target.starts_with("timestamp(");
            if temporal
                && (sealdb_expression::sql_mode_flag("STRICT_TRANS_TABLES")
                    || sealdb_expression::sql_mode_flag("STRICT_ALL_TABLES"))
                && matches!(&*c.expr, ExprNode::Value(v) if matches!(v.datum, Datum::Bytes(_)))
            {
                return false;
            }
            is_constant(&c.expr)
        }
        ExprNode::InList(i) => is_constant(&i.expr) && i.list.iter().all(is_constant),
        ExprNode::Between(b) => is_constant(&b.expr) && is_constant(&b.low) && is_constant(&b.high),
        ExprNode::Like(l) => is_constant(&l.expr) && is_constant(&l.pattern),
        ExprNode::IsNull(i) => is_constant(&i.expr),
        ExprNode::Case(c) => {
            c.operand.as_ref().map(|e| is_constant(e)).unwrap_or(true)
                && c.when_then
                    .iter()
                    .all(|(w, t)| is_constant(w) && is_constant(t))
                && c.else_expr.as_ref().map(|e| is_constant(e)).unwrap_or(true)
        }
        ExprNode::Exists(_)
        | ExprNode::InSubquery(_)
        | ExprNode::ScalarSubquery(_)
        | ExprNode::QuantifiedCmp(_)
        | ExprNode::Window(_)
        | ExprNode::Row(_) => false,
    }
}

fn value(datum: Datum) -> ExprNode {
    ExprNode::Value(ValueExpr { datum })
}

fn as_const(expr: &ExprNode) -> Option<&Datum> {
    match expr {
        ExprNode::Value(v) => Some(&v.datum),
        _ => None,
    }
}

/// TiDB `ifnull(NULL, x)` / `if(<const>, x, y)` / `coalesce` short-circuit.
fn fold_control(func: &sealdb_parser::ast::expressions::FuncCallExpr) -> Option<ExprNode> {
    let name = func.name.to_ascii_lowercase();
    let coerce_branch = |branch: &ExprNode, scale: Option<i64>| -> ExprNode {
        if let (Some(scale), ExprNode::Value(v)) = (scale, branch) {
            return ExprNode::Value(ValueExpr {
                datum: sealdb_expression::decimal_coerce_datum(v.datum.clone(), scale),
            });
        }
        branch.clone()
    };
    match name.as_str() {
        // `ifnull(const, x)` keeps the constant when it is not NULL.
        "ifnull" | "nvl" if func.args.len() == 2 => {
            let first = as_const(&func.args[0])?;
            let taken = if first.is_null() {
                &func.args[1]
            } else {
                &func.args[0]
            };
            let scale = sealdb_expression::unified_decimal_scale(&[&func.args[0], &func.args[1]]);
            Some(coerce_branch(taken, scale))
        }
        "if" if func.args.len() == 3 => {
            let cond = as_const(&func.args[0])?;
            let taken = if truthy(cond)? {
                &func.args[1]
            } else {
                &func.args[2]
            };
            let scale = sealdb_expression::unified_decimal_scale(&[&func.args[1], &func.args[2]]);
            Some(coerce_branch(taken, scale))
        }
        "coalesce" => {
            for arg in &func.args {
                let datum = as_const(arg)?;
                if !datum.is_null() {
                    return Some(arg.clone());
                }
            }
            None
        }
        _ => None,
    }
}

/// TiDB short-circuits a CASE whose operand/conditions are constant: the
/// chosen branch replaces the whole expression.
fn fold_case_control(case: &sealdb_parser::ast::expressions::CaseExpr) -> Option<ExprNode> {
    let coerce_branch = |branch: &ExprNode, scale: Option<i64>| -> ExprNode {
        if let (Some(scale), ExprNode::Value(v)) = (scale, branch) {
            return ExprNode::Value(ValueExpr {
                datum: sealdb_expression::decimal_coerce_datum(v.datum.clone(), scale),
            });
        }
        branch.clone()
    };
    let mut branches: Vec<&ExprNode> = case.when_then.iter().map(|(_, t)| t).collect();
    if let Some(e) = &case.else_expr {
        branches.push(e);
    }
    let scale = sealdb_expression::unified_decimal_scale(&branches);
    match &case.operand {
        Some(operand) => {
            let operand = as_const(operand)?;
            for (when, then) in &case.when_then {
                let when_value = as_const(when)?;
                let matched = !operand.is_null()
                    && !when_value.is_null()
                    && sealdb_expression::datum_sql_eq(operand, when_value).unwrap_or(false);
                if matched {
                    return Some(coerce_branch(then, scale));
                }
            }
            case.else_expr
                .as_ref()
                .map(|e| coerce_branch(e, scale))
        }
        None => {
            for (when, then) in &case.when_then {
                let cond = as_const(when)?;
                if truthy(cond)? {
                    return Some(coerce_branch(then, scale));
                }
            }
            match &case.else_expr {
                Some(e) => Some(coerce_branch(e, scale)),
                None => Some(ExprNode::Value(ValueExpr {
                    datum: Datum::Null,
                })),
            }
        }
    }
}

/// Bottom-up constant folding. Returns `None` when nothing changed so callers
/// can skip cloning the containing plan node.
pub fn fold_constants(expr: &ExprNode) -> Option<ExprNode> {
    fold_constants_opts(
        expr,
        true,
        FoldCtx {
            select: None,
            is: None,
            current_db: "",
        },
    )
}

/// Statement context for the collation-aware contradiction check: two
/// equalities on one column only conflict when the values differ under that
/// column's collation (`a = 'a' AND a = 'A'` is satisfiable in
/// `utf8mb4_general_ci`).
#[derive(Clone, Copy)]
struct FoldCtx<'a> {
    select: Option<&'a SelectStmt>,
    is: Option<&'a InfoSchema>,
    current_db: &'a str,
}

/// Like [`fold_constants`], but when `collapse_conflicts` is false keeps
/// contradictory equalities (`a = 1 AND a = 2`) intact so memtable extractors
/// can turn them into `skip_request` / `skip_inspection`.
fn fold_constants_opts(
    expr: &ExprNode,
    collapse_conflicts: bool,
    ctx: FoldCtx<'_>,
) -> Option<ExprNode> {
    // `ifnull(const, x)` / `if(<const>, x, y)` / `coalesce` / `case when const`:
    // TiDB picks the decided branch without evaluating the other branches, so
    // `if(1, 1, 1/0)` neither warns nor folds the unreachable division.
    match expr {
        ExprNode::Func(f) => {
            if let Some(branch) = fold_control(f) {
                return Some(
                    fold_constants_opts(&branch, collapse_conflicts, ctx).unwrap_or(branch),
                );
            }
        }
        ExprNode::Case(c) => {
            if let Some(branch) = fold_case_control(c) {
                return Some(
                    fold_constants_opts(&branch, collapse_conflicts, ctx).unwrap_or(branch),
                );
            }
        }
        _ => {}
    }
    let mut changed = false;
    let rebuilt = fold_children(expr, &mut changed, collapse_conflicts, ctx);
    // `ifnull(NULL, x)` / `if(<const>, x, y)` / `coalesce`: TiDB replaces the
    // function with the decided branch even when that branch is not constant.
    if let ExprNode::Func(f) = &rebuilt
        && let Some(branch) = fold_control(f)
    {
        return Some(fold_constants_opts(&branch, collapse_conflicts, ctx).unwrap_or(branch));
    }
    if let ExprNode::Case(c) = &rebuilt
        && let Some(branch) = fold_case_control(c)
    {
        return Some(fold_constants_opts(&branch, collapse_conflicts, ctx).unwrap_or(branch));
    }
    if !changed && !is_constant(&rebuilt) {
        return None;
    }
    // A JSON cast is part of the predicate TiDB prints (`cast(1, json BINARY)`);
    // folding it to a JSON literal would lose the comparison type information.
    // A `cast(… AS BINARY)` constant is the same: the binary charset is what
    // makes `col = cast('a' AS BINARY)` case-sensitive, so the node has to
    // survive until evaluation (and EXPLAIN prints the plain literal).
    if let ExprNode::Cast(cast) = &rebuilt
        && (cast.target.to_ascii_lowercase().contains("json")
            || sealdb_parser::ast::expressions::is_binary_cast_target(&cast.target))
    {
        return changed.then_some(rebuilt);
    }
    // Keep a constant division/modulo by zero in the plan: its runtime
    // evaluation carries the statement warning (and lazy IF/CASE branches must
    // not trigger it at plan time).
    if let ExprNode::Binary(b) = &rebuilt
        && matches!(
            b.op,
            sealdb_parser::opcode::Op::Div | sealdb_parser::opcode::Op::Mod
        )
        && matches!(b.right.as_ref(), ExprNode::Value(v) if sealdb_expression::truthy(&v.datum) == Some(false))
    {
        return changed.then_some(rebuilt);
    }
    if let Some(folded) = try_eval(&rebuilt) {
        return Some(folded);
    }
    changed.then_some(rebuilt)
}

fn fold_children(
    expr: &ExprNode,
    changed: &mut bool,
    collapse_conflicts: bool,
    ctx: FoldCtx<'_>,
) -> ExprNode {
    fn fold(
        e: &ExprNode,
        changed: &mut bool,
        collapse_conflicts: bool,
        ctx: FoldCtx<'_>,
    ) -> ExprNode {
        match fold_constants_opts(e, collapse_conflicts, ctx) {
            Some(folded) => {
                *changed = true;
                folded
            }
            None => e.clone(),
        }
    }
    use sealdb_parser::ast::expressions as ast;
    match expr {
        ExprNode::Binary(b) => {
            let left = fold(&b.left, changed, collapse_conflicts, ctx);
            let right = fold(&b.right, changed, collapse_conflicts, ctx);
            // Short-circuit boolean folds TiDB applies even with a non-constant
            // sibling: `x AND false` → `0`. A NULL operand only folds when the
            // other side is constant as well: `x AND NULL` stays in place
            // (TiDB prints `and(t.c0, NULL)` and the runtime can still turn the
            // whole expression false when `x` is `0`).
            if b.op == sealdb_parser::opcode::Op::LogicAnd {
                let is_false = |side: &ExprNode| matches!(side, ExprNode::Value(v) if truthy(&v.datum) == Some(false));
                if is_false(&left) || is_false(&right) {
                    *changed = true;
                    return ExprNode::Value(ValueExpr {
                        datum: Datum::I64(0),
                    });
                }
                let left_null = matches!(&left, ExprNode::Value(v) if v.datum.is_null());
                let right_null = matches!(&right, ExprNode::Value(v) if v.datum.is_null());
                let other_const = if left_null {
                    matches!(&right, ExprNode::Value(_))
                } else if right_null {
                    matches!(&left, ExprNode::Value(_))
                } else {
                    false
                };
                if other_const && (left_null || right_null) {
                    *changed = true;
                    return ExprNode::Value(ValueExpr { datum: Datum::Null });
                }
            }
            if b.op == sealdb_parser::opcode::Op::LogicOr {
                // `1 or col` is a tautology TiDB folds away, but a comparison
                // arm stays: `where 1 or t.a = 1` keeps
                // `or(1, or(eq(t.a, 1), …))`, and PropagateConstant leaves
                // `or(eq(b1, 1), 1)` in place.
                for (side, other) in [(&left, &right), (&right, &left)] {
                    if let ExprNode::Value(v) = side
                        && !v.datum.is_null()
                        && truthy(&v.datum) == Some(true)
                        && matches!(other, ExprNode::Column(_))
                    {
                        *changed = true;
                        return ExprNode::Value(ValueExpr {
                            datum: Datum::I64(1),
                        });
                    }
                }
            }
            // `col = NULL` / `col < NULL` with a non-null-safe comparison: SQL
            // UNKNOWN, which TiDB folds to a zero-row plan under WHERE.
            // `<>` is the exception: TiDB keeps `ne(col, NULL)` as a residual
            // cop filter (`… and f in (1,2,3)` still prints both predicates),
            // so folding it would turn the scan into a `TableDual`.
            if matches!(
                b.op,
                sealdb_parser::opcode::Op::Eq
                    | sealdb_parser::opcode::Op::Lt
                    | sealdb_parser::opcode::Op::Le
                    | sealdb_parser::opcode::Op::Gt
                    | sealdb_parser::opcode::Op::Ge
            ) {
                let null_side = matches!(&left, ExprNode::Value(v) if v.datum.is_null())
                    || matches!(&right, ExprNode::Value(v) if v.datum.is_null());
                if null_side {
                    *changed = true;
                    return ExprNode::Value(ValueExpr { datum: Datum::Null });
                }
            }
            let rebuilt = ExprNode::Binary(ast::BinaryOpExpr {
                left: Box::new(left),
                op: b.op,
                right: Box::new(right),
                single_cnf_item: b.single_cnf_item,
            });
            // Nested `a = 2 AND a = 3` (e.g. inside an OR arm) is unsatisfiable:
            // fold it to `0` so TiDB shapes like `or(eq(a, 1), 0)` appear.
            // Memtable extractors need the conflict intact → skip when asked.
            if collapse_conflicts
                && b.op == sealdb_parser::opcode::Op::LogicAnd
                && (has_conflicting_equalities(&rebuilt, ctx.select, ctx.is, ctx.current_db)
                    || (ctx
                        .select
                        .is_some_and(|s| !from_is_partitioned(s, ctx.is, ctx.current_db))
                        && has_conflicting_ranges(&rebuilt)))
            {
                *changed = true;
                return ExprNode::Value(ValueExpr {
                    datum: Datum::I64(0),
                });
            }
            rebuilt
        }
        ExprNode::Unary(u) => {
            let inner = fold(&u.expr, changed, collapse_conflicts, ctx);
            if matches!(
                u.op,
                sealdb_parser::opcode::Op::Not | sealdb_parser::opcode::Op::Not2
            ) {
                // Push NOT through a boolean AND/OR when one operand is a
                // constant (`not(and('4', x))` → `or(0, not(x))`), matching
                // TiDB's predicate simplification. Both-nonconstant shapes
                // keep their `not(and(...))` form.
                if let ExprNode::Binary(bin) = &inner
                    && matches!(
                        bin.op,
                        sealdb_parser::opcode::Op::LogicAnd | sealdb_parser::opcode::Op::LogicOr
                    )
                    && (is_constant(&bin.left) || is_constant(&bin.right))
                {
                    let push = |side: &ExprNode, changed: &mut bool| {
                        let negated = ExprNode::Unary(ast::UnaryOpExpr {
                            op: u.op,
                            expr: Box::new(side.clone()),
                        });
                        fold_constants_opts(&negated, collapse_conflicts, ctx).unwrap_or(negated)
                    };
                    let left = push(&bin.left, changed);
                    let right = push(&bin.right, changed);
                    let op = if bin.op == sealdb_parser::opcode::Op::LogicAnd {
                        sealdb_parser::opcode::Op::LogicOr
                    } else {
                        sealdb_parser::opcode::Op::LogicAnd
                    };
                    *changed = true;
                    let rebuilt = ExprNode::Binary(ast::BinaryOpExpr {
                        left: Box::new(left),
                        op,
                        right: Box::new(right),
                        single_cnf_item: false,
                    });
                    return fold_constants_opts(&rebuilt, collapse_conflicts, ctx)
                        .unwrap_or(rebuilt);
                }
                // A constant operand under NOT folds with MySQL truthiness
                // (`not('4')` → 0).
                if let Some(datum) = as_const(&inner) {
                    *changed = true;
                    return ExprNode::Value(ValueExpr {
                        datum: match truthy(datum) {
                            Some(v) => Datum::I64(i64::from(!v)),
                            None => Datum::Null,
                        },
                    });
                }
            }
            ExprNode::Unary(ast::UnaryOpExpr {
                op: u.op,
                expr: Box::new(inner),
            })
        }
        ExprNode::Func(f) => ExprNode::Func(ast::FuncCallExpr {
            name: f.name.clone(),
            args: f
                .args
                .iter()
                .map(|a| fold(a, changed, collapse_conflicts, ctx))
                .collect(),
            distinct: f.distinct,
            order_by: Vec::new(),
            separator: None,
        }),
        ExprNode::Cast(c) => ExprNode::Cast(ast::FuncCastExpr {
            expr: Box::new(fold(&c.expr, changed, collapse_conflicts, ctx)),
            target: c.target.clone(),
            json: c.json,
        }),
        ExprNode::InList(i) => ExprNode::InList(ast::InListExpr {
            expr: Box::new(fold(&i.expr, changed, collapse_conflicts, ctx)),
            not: i.not,
            list: i
                .list
                .iter()
                .map(|a| fold(a, changed, collapse_conflicts, ctx))
                .collect(),
        }),
        ExprNode::Between(b) => ExprNode::Between(ast::BetweenExpr {
            expr: Box::new(fold(&b.expr, changed, collapse_conflicts, ctx)),
            not: b.not,
            low: Box::new(fold(&b.low, changed, collapse_conflicts, ctx)),
            high: Box::new(fold(&b.high, changed, collapse_conflicts, ctx)),
        }),
        ExprNode::Like(l) => ExprNode::Like(ast::PatternLikeExpr {
            expr: Box::new(fold(&l.expr, changed, collapse_conflicts, ctx)),
            not: l.not,
            pattern: Box::new(fold(&l.pattern, changed, collapse_conflicts, ctx)),
            ci: l.ci,
        }),
        ExprNode::IsNull(i) => ExprNode::IsNull(ast::IsNullExpr {
            expr: Box::new(fold(&i.expr, changed, collapse_conflicts, ctx)),
            not: i.not,
        }),
        ExprNode::Case(c) => ExprNode::Case(ast::CaseExpr {
            operand: c
                .operand
                .as_ref()
                .map(|e| Box::new(fold(e, changed, collapse_conflicts, ctx))),
            when_then: c
                .when_then
                .iter()
                .map(|(w, t)| {
                    (
                        fold(w, changed, collapse_conflicts, ctx),
                        fold(t, changed, collapse_conflicts, ctx),
                    )
                })
                .collect(),
            else_expr: c
                .else_expr
                .as_ref()
                .map(|e| Box::new(fold(e, changed, collapse_conflicts, ctx))),
        }),
        other => other.clone(),
    }
}

/// A literal `NULL` anywhere in the tree (used to keep TiDB's "inlined view
/// column" shape: TiDB substitutes the view's `NULL AS col` *after* its
/// constant-fold pass, so the enclosing expression stays unfolded).
fn has_null_literal(expr: &ExprNode) -> bool {
    match expr {
        ExprNode::Value(v) => v.datum.is_null(),
        ExprNode::Binary(b) => has_null_literal(&b.left) || has_null_literal(&b.right),
        ExprNode::Unary(u) => has_null_literal(&u.expr),
        ExprNode::Func(f) => f.args.iter().any(has_null_literal),
        ExprNode::Cast(c) => has_null_literal(&c.expr),
        ExprNode::InList(i) => has_null_literal(&i.expr) || i.list.iter().any(has_null_literal),
        ExprNode::Between(b) => {
            has_null_literal(&b.expr) || has_null_literal(&b.low) || has_null_literal(&b.high)
        }
        ExprNode::Like(l) => has_null_literal(&l.expr) || has_null_literal(&l.pattern),
        ExprNode::IsNull(i) => has_null_literal(&i.expr),
        ExprNode::Case(c) => {
            c.operand.as_ref().is_some_and(|e| has_null_literal(e))
                || c.when_then
                    .iter()
                    .any(|(w, t)| has_null_literal(w) || has_null_literal(t))
                || c.else_expr.as_ref().is_some_and(|e| has_null_literal(e))
        }
        _ => false,
    }
}

/// Evaluate a rebuilt expression that is fully constant. `None` means "leave
/// it to the executor".
fn try_eval(expr: &ExprNode) -> Option<ExprNode> {
    if !is_constant(expr) {
        return None;
    }
    if has_null_literal(expr) {
        return None;
    }
    // TiDB's parser produces a negative literal directly; SealDB keeps the
    // `unary minus` node so the planner sees the same AST shape (folding it
    // would change how range/NDV code reads `-9223372036854775808`).
    if matches!(expr, ExprNode::Unary(_)) {
        return None;
    }
    // Never fold a bare literal into itself.
    if matches!(expr, ExprNode::Value(_)) {
        return None;
    }
    // TiDB keeps a constant `JSON_ARRAY(...)` in the predicate so the JSON
    // arguments are still visible to downstream type handling (`cast(…, json
    // BINARY)` inside `JSON_OVERLAPS` / `JSON_CONTAINS`).
    if let ExprNode::Func(func) = expr
        && func.name.eq_ignore_ascii_case("json_array")
    {
        return None;
    }
    sealdb_expression::with_suppressed_warnings(|| eval_expr(expr).ok().map(value))
}

/// Whether the statement's single FROM table is partitioned. Conflicting
/// ranges on partitioned tables stay as predicates so prune can emit
/// `partition:dual` instead of folding the whole plan to `TableDual`.
fn from_is_partitioned(select: &SelectStmt, is: Option<&InfoSchema>, current_db: &str) -> bool {
    let Some(is) = is else {
        return false;
    };
    let Some(from) = select.from.as_ref() else {
        return false;
    };
    let (db, table) = from.qualified(current_db);
    is.table_by_name(&db, &table)
        .and_then(|info| info.partition.as_ref())
        .is_some_and(|p| p.enable && !p.definitions.is_empty())
}

/// `a > 2 AND a < 1` (and similar CNF range intersections) collapses to empty.
///
/// Only numeric / temporal bounds participate: string ranges need the column
/// collation (`a > 'c' AND a < 'Q'` under `utf8mb4_unicode_ci` is non-empty
/// even though ASCII `'c' > 'Q'`).
///
/// The written table qualifier is part of the identity (same as
/// [`has_conflicting_equalities`]): `q.a = 1 AND q1.a = 2` are point ranges on
/// two different CTE reads, not a contradiction on one column.
fn has_conflicting_ranges(expr: &ExprNode) -> bool {
    use std::collections::HashMap;
    // `(table_qualifier_lower, column_lower)` — `None` table stays distinct
    // from a written alias, matching equality conflict rules.
    let mut by_col: HashMap<(Option<String>, String), Vec<sealdb_statistics::pseudo::Bounds>> =
        HashMap::new();
    for conjunct in expr.split_cnf_all() {
        // Only ordered comparisons / BETWEEN: TiDB's PredicateSimplification
        // keeps `IN (2) AND <> 2` as a zero-row Selection, not TableDual.
        // Equality conflicts go through [`has_conflicting_equalities`].
        if !is_ordered_range_conjunct(&conjunct) {
            continue;
        }
        let Some((name, sets)) = sealdb_statistics::pseudo::conjunct_bound_sets(&conjunct) else {
            continue;
        };
        // String / binary / hex (`0xc484`) bounds need collation or byte-order
        // rules TiDB's ranger applies after type coercion — ASCII / integer
        // compare of the raw datums can spuriously empty a satisfiable range
        // (`col >= 0xc484 AND col <= 0xc3b3` still matches UTF-8 `Ȇ`).
        if sets.iter().any(|(lo, hi)| {
            matches!(
                lo,
                Some((Datum::Bytes(_) | Datum::Bit(_) | Datum::Enum(_), _))
            ) || matches!(
                hi,
                Some((Datum::Bytes(_) | Datum::Bit(_) | Datum::Enum(_), _))
            )
        }) {
            continue;
        }
        let table = range_conjunct_table(&conjunct).map(|t| t.to_ascii_lowercase());
        let key = (table, name.to_ascii_lowercase());
        match by_col.get_mut(&key) {
            None => {
                by_col.insert(key, sets);
            }
            Some(current) => {
                sealdb_statistics::pseudo::intersect_sets(current, &sets);
                if current.is_empty() {
                    return true;
                }
            }
        }
    }
    false
}

/// `col <op> const` / `BETWEEN` (and their `NOT` forms) — the shapes Dual-fold
/// when their intersection is empty (`a > 2 AND a < 1`).
fn is_ordered_range_conjunct(expr: &ExprNode) -> bool {
    match expr {
        ExprNode::Binary(bin) => matches!(
            bin.op,
            sealdb_parser::opcode::Op::Lt
                | sealdb_parser::opcode::Op::Le
                | sealdb_parser::opcode::Op::Gt
                | sealdb_parser::opcode::Op::Ge
        ),
        ExprNode::Between(_) => true,
        ExprNode::Unary(u) if u.op == sealdb_parser::opcode::Op::Not => {
            is_ordered_range_conjunct(&u.expr)
        }
        _ => false,
    }
}

/// Table qualifier written on a column-vs-const / IN / BETWEEN / LIKE conjunct
/// (or `None` when the column is unqualified / the key is an expression).
fn range_conjunct_table(expr: &ExprNode) -> Option<String> {
    match expr {
        ExprNode::Binary(bin) => match (bin.left.as_ref(), bin.right.as_ref()) {
            (ExprNode::Column(col), _) | (_, ExprNode::Column(col)) => col.table.clone(),
            _ => None,
        },
        ExprNode::InList(list) => match list.expr.as_ref() {
            ExprNode::Column(col) => col.table.clone(),
            _ => None,
        },
        ExprNode::Between(b) => match b.expr.as_ref() {
            ExprNode::Column(col) => col.table.clone(),
            _ => None,
        },
        ExprNode::Like(like) => match like.expr.as_ref() {
            ExprNode::Column(col) => col.table.clone(),
            _ => None,
        },
        ExprNode::Unary(u) if u.op == sealdb_parser::opcode::Op::Not => {
            range_conjunct_table(&u.expr)
        }
        _ => None,
    }
}

/// `true` when two constant equalities on the same column disagree
/// (`a = 1 AND a = 2`), which no row can satisfy.
///
/// The column's table qualifier is part of the identity: the same CTE read
/// twice (`FROM q, q q1 WHERE q.a = 1 AND q1.a = 2`) constrains two different
/// scans, not one column twice.
fn has_conflicting_equalities(
    expr: &ExprNode,
    select: Option<&SelectStmt>,
    is: Option<&InfoSchema>,
    current_db: &str,
) -> bool {
    let equalities: Vec<(Option<String>, String, Datum)> = expr
        .split_cnf()
        .into_iter()
        .filter_map(|conjunct| qualified_column_const(&conjunct))
        .collect();
    equalities
        .iter()
        .enumerate()
        .any(|(i, (table, column, value))| {
            equalities[i + 1..]
                .iter()
                .any(|(other_table, other_column, other_value)| {
                    let same_table = match (table, other_table) {
                        // An unqualified name resolves to the single table in
                        // scope; a qualified one to its alias.
                        (None, None) => true,
                        (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
                        _ => false,
                    };
                    if !same_table || !column.eq_ignore_ascii_case(other_column) {
                        return false;
                    }
                    // `a = 'a' AND a = 'A'` is satisfiable under a
                    // case-insensitive collation (`utf8mb4_general_ci`).
                    let collation =
                        column_collation(select, table.as_deref(), column, is, current_db);
                    match collation {
                        Some(collation) => !eq_under_collation(&collation, value, other_value),
                        None => value.compare(other_value) != std::cmp::Ordering::Equal,
                    }
                })
        })
}

/// Collation of a `col = const` equality's column, resolved through the
/// statement's FROM table (only string columns carry one).
fn column_collation(
    select: Option<&SelectStmt>,
    table: Option<&str>,
    column: &str,
    is: Option<&InfoSchema>,
    current_db: &str,
) -> Option<String> {
    let is = is?;
    let resolve = |name: &str| -> Option<String> {
        let info = is.table_by_name(current_db, name)?;
        let col = info
            .columns
            .iter()
            .find(|c| c.name.o().eq_ignore_ascii_case(column))?;
        let ft = &col.field_type;
        (ft.eval_type() == sealdb_types::field_type::EvalType::String
            && !ft.charset.is_empty()
            && !ft.charset.eq_ignore_ascii_case("binary")
            && !ft.collate.eq_ignore_ascii_case("binary"))
        .then(|| ft.collate.clone())
    };
    if let Some(table) = table {
        return resolve(table);
    }
    // Unqualified: the single table in FROM (verified by the column lookup).
    let from = select?.from.as_ref()?;
    resolve(from.resolve_name())
}

/// `true` when the column is a string type stored under the `binary`
/// collation (`VARBINARY`, `BLOB`, `CHAR … BINARY`).
///
/// TiDB `unsatisfiable` only folds a contradicting OR branch when the literal
/// compares under a collation compatible with the column's. A string literal
/// carries the connection collation, which is never compatible with `binary`,
/// so `a = 'a' AND (a > 'a' OR …)` keeps its OR for a `VARBINARY` column while
/// an `INT` column collapses.
fn binary_string_column(
    select: &SelectStmt,
    column: &sealdb_parser::ast::expressions::ColumnNameExpr,
    is: Option<&InfoSchema>,
    current_db: &str,
) -> bool {
    binary_string_column_parts(
        select,
        column.table.as_deref(),
        &column.name,
        is,
        current_db,
    )
}

/// TiDB `ColumnSubstitute` PAD SPACE guard (issue #53730): a constant is not
/// propagated into `length(col)` when `col` uses a PAD SPACE collation
/// (`utf8_bin` / `utf8mb4_bin`). `ColumnSubstitute` fails the whole CNF item
/// when one argument cannot be rewritten, so the item (typically an `or`)
/// keeps its arms exactly as written even when another arm is contradicted by
/// a pin (`code = 'a12' AND (length(code) = 5 OR code < 'a00')`).
pub(crate) fn length_pad_space_guard(
    info: Option<&sealdb_meta::model::table::TableInfo>,
    pins: &[String],
    expr: &ExprNode,
) -> bool {
    use sealdb_parser::ast::expressions::ExprNode;
    fn pad_space(info: Option<&sealdb_meta::model::table::TableInfo>, name: &str) -> bool {
        let Some(info) = info else {
            return false;
        };
        info.columns
            .iter()
            .find(|c| c.name.o().eq_ignore_ascii_case(name))
            .is_some_and(|c| {
                let ft = &c.field_type;
                ft.collate.eq_ignore_ascii_case("utf8_bin")
                    || ft.collate.eq_ignore_ascii_case("utf8mb4_bin")
            })
    }
    fn walk(
        info: Option<&sealdb_meta::model::table::TableInfo>,
        pins: &[String],
        expr: &ExprNode,
    ) -> bool {
        match expr {
            ExprNode::Func(f) if f.name.eq_ignore_ascii_case("length") => {
                if let [ExprNode::Column(c)] = f.args.as_slice()
                    && pins.iter().any(|p| p.eq_ignore_ascii_case(&c.name))
                    && pad_space(info, &c.name)
                {
                    return true;
                }
                f.args.iter().any(|arg| walk(info, pins, arg))
            }
            ExprNode::Binary(b) => walk(info, pins, &b.left) || walk(info, pins, &b.right),
            ExprNode::Unary(u) => walk(info, pins, &u.expr),
            ExprNode::Cast(c) => walk(info, pins, &c.expr),
            ExprNode::IsNull(n) => walk(info, pins, &n.expr),
            ExprNode::Func(f) => f.args.iter().any(|arg| walk(info, pins, arg)),
            ExprNode::InList(i) => {
                walk(info, pins, &i.expr) || i.list.iter().any(|arg| walk(info, pins, arg))
            }
            ExprNode::Between(b) => {
                walk(info, pins, &b.expr) || walk(info, pins, &b.low) || walk(info, pins, &b.high)
            }
            ExprNode::Like(l) => walk(info, pins, &l.expr) || walk(info, pins, &l.pattern),
            _ => false,
        }
    }
    walk(info, pins, expr)
}

/// [`binary_string_column`] for a written table qualifier and column name.
pub(crate) fn binary_string_column_parts(
    select: &SelectStmt,
    table: Option<&str>,
    name: &str,
    is: Option<&InfoSchema>,
    current_db: &str,
) -> bool {
    let Some(is) = is else {
        return false;
    };
    let resolve = |table: &str| -> bool {
        let Some(info) = is.table_by_name(current_db, table) else {
            return false;
        };
        let Some(col) = info
            .columns
            .iter()
            .find(|c| c.name.o().eq_ignore_ascii_case(name))
        else {
            return false;
        };
        let ft = &col.field_type;
        ft.eval_type() == sealdb_types::field_type::EvalType::String
            && (ft.charset.eq_ignore_ascii_case("binary")
                || ft.collate.eq_ignore_ascii_case("binary"))
    };
    match table {
        Some(table) => resolve(table),
        None => select
            .from
            .as_ref()
            .is_some_and(|from| resolve(from.resolve_name())),
    }
}

/// `true` when the column is an ENUM/SET type: substituting `col = 'label'`
/// with the label bytes loses the member index used by numeric comparisons
/// (`enum_col > 1 AND enum_col = 'b'` is satisfiable in TiDB).
pub(crate) fn enum_set_column_parts(
    select: &SelectStmt,
    table: Option<&str>,
    name: &str,
    is: Option<&InfoSchema>,
    current_db: &str,
) -> bool {
    let Some(is) = is else {
        return false;
    };
    let resolve = |table: &str| -> bool {
        let Some(info) = is.table_by_name(current_db, table) else {
            return false;
        };
        info.columns
            .iter()
            .find(|c| c.name.o().eq_ignore_ascii_case(name))
            .is_some_and(|c| {
                matches!(
                    c.field_type.tp,
                    sealdb_types::field_type::TYPE_ENUM | sealdb_types::field_type::TYPE_SET
                )
            })
    };
    match table {
        Some(table) => resolve(table),
        None => select
            .from
            .as_ref()
            .is_some_and(|from| resolve(from.resolve_name())),
    }
}

/// A constant that participates in string collation.
fn is_string_datum(value: &Datum) -> bool {
    matches!(value, Datum::Bytes(_) | Datum::Bit(_) | Datum::Enum(_))
}

/// Datum equality using `collation` (MySQL string comparison) instead of raw
/// bytes: `'a'` and `'A'` are equal under `utf8mb4_general_ci`.
fn eq_under_collation(collation: &str, left: &Datum, right: &Datum) -> bool {
    let strings = |d: &Datum| matches!(d, Datum::Bytes(_) | Datum::Bit(_));
    if !strings(left) || !strings(right) {
        return left.compare(right).is_eq();
    }
    let mode = sealdb_expression::CollateMode::from_name(collation);
    sealdb_expression::with_collation(mode, || {
        sealdb_expression::datum_sql_cmp(left, right).is_ok_and(|ord| ord.is_eq())
    })
}

/// `col = const` keeping the written table qualifier (`None` when unqualified).
fn qualified_column_const(expr: &ExprNode) -> Option<(Option<String>, String, Datum)> {
    let ExprNode::Binary(bin) = expr else {
        return None;
    };
    if !matches!(
        bin.op,
        sealdb_parser::opcode::Op::Eq | sealdb_parser::opcode::Op::NullSafeEq
    ) {
        return None;
    }
    let (column, other) = match (bin.left.as_ref(), bin.right.as_ref()) {
        (ExprNode::Column(column), other) | (other, ExprNode::Column(column)) => (column, other),
        _ => return None,
    };
    other.const_datum().map(|value| {
        (
            column.table.clone(),
            column.name.to_ascii_lowercase(),
            value,
        )
    })
}

/// TiDB `PredicateSimplification`: the predicate kinds it can reason about.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PredKind {
    InList,
    NotEqual,
    Equal,
    LessThan,
    GreaterThan,
    LessThanOrEqual,
    GreaterThanOrEqual,
    Or,
    Other,
}

impl PredKind {
    /// TiDB `comparisonPred`: comparisons collapse to one "scalar" bucket.
    fn comparison(self) -> PredKind {
        match self {
            PredKind::Equal
            | PredKind::LessThan
            | PredKind::GreaterThan
            | PredKind::LessThanOrEqual
            | PredKind::GreaterThanOrEqual => PredKind::Other,
            other => other,
        }
    }
}

/// Same-column identity TiDB gets from its `Column` pointers.
fn same_column(
    left: &sealdb_parser::ast::expressions::ColumnNameExpr,
    right: &sealdb_parser::ast::expressions::ColumnNameExpr,
) -> bool {
    let norm = |table: &Option<String>| table.as_deref().map(|t| t.to_ascii_lowercase());
    norm(&left.table) == norm(&right.table) && left.name.eq_ignore_ascii_case(&right.name)
}

/// `col <op> const`; the column may be on either side (`1 < f`).
fn comparison_parts(
    expr: &ExprNode,
) -> Option<(
    &sealdb_parser::ast::expressions::ColumnNameExpr,
    sealdb_parser::opcode::Op,
    Datum,
)> {
    use sealdb_parser::opcode::Op;
    let ExprNode::Binary(bin) = expr else {
        return None;
    };
    let op = match bin.op {
        Op::Eq => Op::Eq,
        Op::Ne => Op::Ne,
        Op::Lt => Op::Lt,
        Op::Gt => Op::Gt,
        Op::Le => Op::Le,
        Op::Ge => Op::Ge,
        _ => return None,
    };
    if let ExprNode::Column(col) = bin.left.as_ref() {
        if let Some(value) = bin.right.const_datum() {
            return Some((col, op, value));
        }
    }
    if let ExprNode::Column(col) = bin.right.as_ref() {
        if let Some(value) = bin.left.const_datum() {
            // Flip the operator so the column stays on the left.
            let flipped = match op {
                Op::Lt => Op::Gt,
                Op::Gt => Op::Lt,
                Op::Le => Op::Ge,
                Op::Ge => Op::Le,
                other => other,
            };
            return Some((col, flipped, value));
        }
    }
    None
}

fn pred_kind(expr: &ExprNode) -> PredKind {
    if let ExprNode::Binary(bin) = expr {
        if bin.op == sealdb_parser::opcode::Op::LogicOr {
            return PredKind::Or;
        }
    }
    if let ExprNode::InList(list) = expr {
        if !list.not {
            if matches!(list.expr.as_ref(), ExprNode::Column(_))
                && list.list.iter().all(|item| item.const_datum().is_some())
            {
                return PredKind::InList;
            }
        }
        return PredKind::Other;
    }
    match comparison_parts(expr).map(|(_, op, _)| op) {
        Some(sealdb_parser::opcode::Op::Eq) => PredKind::Equal,
        Some(sealdb_parser::opcode::Op::Ne) => PredKind::NotEqual,
        Some(sealdb_parser::opcode::Op::Lt) => PredKind::LessThan,
        Some(sealdb_parser::opcode::Op::Gt) => PredKind::GreaterThan,
        Some(sealdb_parser::opcode::Op::Le) => PredKind::LessThanOrEqual,
        Some(sealdb_parser::opcode::Op::Ge) => PredKind::GreaterThanOrEqual,
        _ => PredKind::Other,
    }
}

/// IN-list and its (column, values) view.
fn in_list_parts(
    expr: &ExprNode,
) -> Option<(&sealdb_parser::ast::expressions::ColumnNameExpr, Vec<Datum>)> {
    let ExprNode::InList(list) = expr else {
        return None;
    };
    if list.not {
        return None;
    }
    let ExprNode::Column(col) = list.expr.as_ref() else {
        return None;
    };
    let values = list
        .list
        .iter()
        .map(|item| item.const_datum())
        .collect::<Option<Vec<_>>>()?;
    Some((col, values))
}

fn constant_is(expr: &ExprNode, expected: bool) -> bool {
    match expr {
        ExprNode::Value(value) => !value.datum.is_null() && truthy(&value.datum) == Some(expected),
        _ => false,
    }
}

/// TiDB `unsatisfiable`: `eq(col, v) AND (col <op> w)` is empty when
/// `v <op> w` evaluates to false.
fn unsatisfiable(
    left: &ExprNode,
    right: &ExprNode,
    binary_col: &dyn Fn(&sealdb_parser::ast::expressions::ColumnNameExpr) -> bool,
) -> bool {
    let (equal, other) = match (pred_kind(left), pred_kind(right)) {
        (PredKind::Equal, _) => (left, right),
        (_, PredKind::Equal) => (right, left),
        _ => return false,
    };
    let Some((equal_col, _, equal_value)) = comparison_parts(equal) else {
        return false;
    };
    let Some((other_col, op, other_value)) = comparison_parts(other) else {
        return false;
    };
    if !same_column(equal_col, other_col) || equal_value.is_null() {
        return false;
    }
    // TiDB compares the literals under the column's collation and bails out
    // when the literal carries an incompatible one (a string literal against a
    // `binary`-collated column).
    if binary_col(equal_col) && (is_string_datum(&equal_value) || is_string_datum(&other_value)) {
        return false;
    }
    let probe = ExprNode::Binary(sealdb_parser::ast::expressions::BinaryOpExpr {
        op,
        left: Box::new(ExprNode::Value(ValueExpr { datum: equal_value })),
        right: Box::new(ExprNode::Value(ValueExpr { datum: other_value })),
        single_cnf_item: false,
    });
    constant_is(&probe, false) || try_eval(&probe).is_some_and(|done| constant_is(&done, false))
}

/// TiDB `updateInPredicate`: prune IN values equal to a `<>` constant.
///
/// Returns the new IN predicate and whether the `<>` predicate must stay:
/// TiDB never leaves the list empty, so when every value is pruned it re-adds
/// the last value and keeps the conflicting `<>` (estimated 0 rows).
fn update_in_predicate(in_pred: &ExprNode, not_eq_pred: &ExprNode) -> Option<(ExprNode, bool)> {
    let (in_col, values) = in_list_parts(in_pred)?;
    let (not_eq_col, op, not_eq_value) = comparison_parts(not_eq_pred)?;
    if op != sealdb_parser::opcode::Op::Ne
        || !same_column(in_col, not_eq_col)
        || not_eq_value.is_null()
    {
        return None;
    }
    let mut kept = Vec::new();
    let mut last = None;
    for value in &values {
        if value.compare(&not_eq_value).is_ne() {
            kept.push(value.clone());
        }
        last = Some(value.clone());
    }
    let special_case = kept.is_empty();
    if special_case {
        kept.push(last?);
    }
    let ExprNode::InList(list) = in_pred else {
        return None;
    };
    let mut out = list.clone();
    out.list = kept
        .into_iter()
        .map(|datum| ExprNode::Value(ValueExpr { datum }))
        .collect();
    Some((ExprNode::InList(out), special_case))
}

/// TiDB `mergeInAndNotEQLists`.
fn merge_in_and_not_equal(preds: &mut Vec<ExprNode>) -> bool {
    let mut changed = false;
    let mut removed = vec![false; preds.len()];
    for i in 0..preds.len() {
        for j in (i + 1)..preds.len() {
            if removed[i] || removed[j] {
                continue;
            }
            let (i_kind, j_kind) = (pred_kind(&preds[i]), pred_kind(&preds[j]));
            let (in_index, ne_index) = match (i_kind, j_kind) {
                (PredKind::NotEqual, PredKind::InList) => (j, i),
                (PredKind::InList, PredKind::NotEqual) => (i, j),
                _ => continue,
            };
            if let Some((updated, special_case)) =
                update_in_predicate(&preds[in_index], &preds[ne_index])
            {
                changed = true;
                preds[in_index] = updated;
                if !special_case {
                    removed[ne_index] = true;
                }
            }
        }
    }
    for index in (0..removed.len()).rev() {
        if removed[index] {
            preds.remove(index);
        }
    }
    changed
}

/// Prune IN-list members that contradict a scalar inequality on the same
/// column: `col < v` keeps only members `< v`. A list left with one member is
/// rewritten to `eq` (TiDB's `foldConstant` folds a one-element IN list the
/// same way), so `col1 < '...' AND col1 IN (a, b, c)` collapses to
/// `eq(col1, a)` plus the bound.
pub(crate) fn prune_in_list_by_scalars(
    preds: &mut [ExprNode],
    table_info: Option<&sealdb_meta::model::table::TableInfo>,
) -> bool {
    use sealdb_parser::opcode::Op;
    // Bounds can appear on either side of their IN list, so collect them first.
    let bounds = preds
        .iter()
        .filter_map(|pred| {
            let (column, op, value) = comparison_parts(pred)?;
            match op {
                Op::Lt | Op::Le | Op::Gt | Op::Ge if !value.is_null() => {
                    Some((column.clone(), op, value))
                }
                _ => None,
            }
        })
        .collect::<Vec<_>>();
    if bounds.is_empty() {
        return false;
    }
    let mut changed = false;
    for pred in preds.iter_mut() {
        let ExprNode::InList(list) = pred else {
            continue;
        };
        if list.not {
            continue;
        }
        let ExprNode::Column(in_col) = list.expr.as_ref() else {
            continue;
        };
        let mut kept: Vec<ExprNode> = Vec::with_capacity(list.list.len());
        for item in &list.list {
            let Some(value) = item.const_datum() else {
                kept.clear();
                break;
            };
            let survives = bounds
                .iter()
                .filter(|(column, _, _)| same_column(in_col, column))
                .all(|(_, op, bound)| {
                    let probe = ExprNode::Binary(sealdb_parser::ast::expressions::BinaryOpExpr {
                        op: *op,
                        left: Box::new(ExprNode::Value(ValueExpr {
                            datum: value.clone(),
                        })),
                        right: Box::new(ExprNode::Value(ValueExpr {
                            datum: bound.clone(),
                        })),
                        single_cnf_item: false,
                    });
                    try_eval(&probe).is_some_and(|folded| constant_is(&folded, true))
                });
            if survives {
                kept.push(item.clone());
            }
        }
        // TiDB never empties the list: an all-pruned list keeps its members and
        // lets the bound estimate the 0 rows.
        if kept.is_empty() || kept.len() == list.list.len() {
            continue;
        }
        changed = true;
        if kept.len() == 1 {
            let mut only = kept.pop().expect("one surviving IN member");
            // A join-side IN list reaches the table reader before the plan
            // builder's temporal coercion, so the surviving literal is still a
            // string: convert it to the column's `Time` datum (TiDB's `eq`
            // carries `1970-12-18 10:53:28.000000`, not a quoted string).
            if let Some(info) = table_info
                && let Some(column) = info
                    .columns
                    .iter()
                    .find(|column| column.name.o().eq_ignore_ascii_case(&in_col.name))
                && let Some(datum) =
                    crate::core::planbuilder::temporal_literal(&only, &column.field_type)
            {
                only = ExprNode::Value(ValueExpr { datum });
            }
            let eq = sealdb_parser::ast::expressions::BinaryOpExpr {
                op: Op::Eq,
                left: Box::new(ExprNode::Column(in_col.clone())),
                right: Box::new(only),
                single_cnf_item: false,
            };
            *pred = ExprNode::Binary(eq);
        } else {
            let mut rebuilt = list.clone();
            rebuilt.list = kept;
            *pred = ExprNode::InList(rebuilt);
        }
    }
    changed
}

/// TiDB `updateOrPredicate`: drop OR branches that contradict `scalar_pred`.
fn update_or_predicate(
    or_pred: &ExprNode,
    scalar_pred: &ExprNode,
    binary_col: &dyn Fn(&sealdb_parser::ast::expressions::ColumnNameExpr) -> bool,
) -> (ExprNode, bool) {
    let ExprNode::Binary(bin) = or_pred else {
        return (or_pred.clone(), false);
    };
    if bin.op != sealdb_parser::opcode::Op::LogicOr {
        return (or_pred.clone(), false);
    }
    let mut changed = false;
    let simplify = |branch: &ExprNode| -> (ExprNode, bool) {
        if pred_kind(branch).comparison() == PredKind::Other
            && !matches!(branch, ExprNode::Value(_))
        {
            if unsatisfiable(branch, scalar_pred, binary_col) {
                return (
                    ExprNode::Value(ValueExpr {
                        datum: Datum::I64(0),
                    }),
                    true,
                );
            }
            return (branch.clone(), false);
        }
        if pred_kind(branch) == PredKind::Or {
            return update_or_predicate(branch, scalar_pred, binary_col);
        }
        (branch.clone(), false)
    };
    let (left, left_changed) = simplify(&bin.left);
    let (right, right_changed) = simplify(&bin.right);
    changed |= left_changed || right_changed;
    let left_empty = constant_is(&left, false);
    let right_empty = constant_is(&right, false);
    if left_empty && right_empty {
        return (
            ExprNode::Value(ValueExpr {
                datum: Datum::I64(0),
            }),
            true,
        );
    }
    if left_empty {
        return (right, true);
    }
    if right_empty {
        return (left, true);
    }
    let rebuilt = ExprNode::Binary(sealdb_parser::ast::expressions::BinaryOpExpr {
        op: sealdb_parser::opcode::Op::LogicOr,
        left: Box::new(left),
        right: Box::new(right),
        single_cnf_item: bin.single_cnf_item,
    });
    (rebuilt, changed)
}

/// TiDB `pruneEmptyORBranches`.
fn prune_empty_or_branches(
    preds: &mut [ExprNode],
    binary_col: &dyn Fn(&sealdb_parser::ast::expressions::ColumnNameExpr) -> bool,
) -> bool {
    let mut changed = false;
    if preds.len() <= 1 {
        return false;
    }
    for i in 0..preds.len() {
        for j in (i + 1)..preds.len() {
            let (i_kind, j_kind) = (
                pred_kind(&preds[i]).comparison(),
                pred_kind(&preds[j]).comparison(),
            );
            let (scalar_index, or_index) = match (i_kind, j_kind) {
                (PredKind::Other, PredKind::Or) => (i, j),
                (PredKind::Or, PredKind::Other) => (j, i),
                _ => continue,
            };
            if matches!(preds[scalar_index], ExprNode::Value(_)) {
                continue;
            }
            let (updated, did_change) =
                update_or_predicate(&preds[or_index], &preds[scalar_index], binary_col);
            if did_change {
                preds[or_index] = updated;
                changed = true;
            }
        }
    }
    changed
}

/// Comparison operators whose result depends on the operands' collation.
fn is_comparison_op(op: sealdb_parser::opcode::Op) -> bool {
    use sealdb_parser::opcode::Op;
    matches!(
        op,
        Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge | Op::NullSafeEq
    )
}

/// Replace a column with a constant value (TiDB `PropagateConstant`).
fn replace_column_with_const(
    expr: &ExprNode,
    columns: &[(Option<String>, String, Datum, Option<String>)],
) -> Option<ExprNode> {
    use sealdb_parser::ast::expressions::BinaryOpExpr;
    let find = |col: &sealdb_parser::ast::expressions::ColumnNameExpr| {
        columns.iter().find(|(table, name, _, _)| {
            let norm = |table: &Option<String>| table.as_deref().map(|t| t.to_ascii_lowercase());
            norm(table) == norm(&col.table) && name.eq_ignore_ascii_case(&col.name)
        })
    };
    let lookup = |col: &sealdb_parser::ast::expressions::ColumnNameExpr| {
        find(col).map(|(_, _, value, _)| value.clone())
    };
    match expr {
        ExprNode::Column(col) => lookup(col).map(|datum| ExprNode::Value(ValueExpr { datum })),
        ExprNode::Binary(bin) => {
            // A column with a case-insensitive collation outranks a function
            // result (MySQL coercibility 2 vs 4), so substituting it into a
            // comparison would compare the constant under the function's
            // binary collation: `t2.b = 'A' AND lower(concat(t1.a,'')) =
            // t2.b` must keep matching the row `b='a'`. TiDB keeps the column
            // and lets the executor derive the collation.
            if is_comparison_op(bin.op) {
                for (side, other) in [(&bin.left, &bin.right), (&bin.right, &bin.left)] {
                    let Some(ExprNode::Column(col)) = Some(side.as_ref()) else {
                        continue;
                    };
                    let non_binary =
                        find(col).is_some_and(|(_, _, _, collation)| collation.is_some());
                    if non_binary && matches!(other.as_ref(), ExprNode::Func(_) | ExprNode::Cast(_))
                    {
                        return None;
                    }
                }
            }
            let left = replace_column_with_const(&bin.left, columns);
            let right = replace_column_with_const(&bin.right, columns);
            if left.is_none() && right.is_none() {
                return None;
            }
            let rebuilt = ExprNode::Binary(BinaryOpExpr {
                op: bin.op,
                left: Box::new(left.unwrap_or_else(|| (*bin.left).clone())),
                right: Box::new(right.unwrap_or_else(|| (*bin.right).clone())),
                single_cnf_item: bin.single_cnf_item,
            });
            // Only fully-constant expressions fold here; TiDB does not
            // short-circuit `or(x, 1)`, and the golden plan keeps it.
            Some(try_eval(&rebuilt).unwrap_or(rebuilt))
        }
        ExprNode::Unary(unary) => replace_column_with_const(&unary.expr, columns).map(|inner| {
            let rebuilt = ExprNode::Unary(sealdb_parser::ast::expressions::UnaryOpExpr {
                op: unary.op,
                expr: Box::new(inner),
            });
            try_eval(&rebuilt).unwrap_or(rebuilt)
        }),
        ExprNode::Func(func) => {
            let mut changed = false;
            let args = func
                .args
                .iter()
                .map(|arg| match replace_column_with_const(arg, columns) {
                    Some(replaced) => {
                        changed = true;
                        replaced
                    }
                    None => arg.clone(),
                })
                .collect::<Vec<_>>();
            if !changed {
                return None;
            }
            let mut rebuilt = func.clone();
            rebuilt.args = args;
            Some(ExprNode::Func(rebuilt))
        }
        ExprNode::Cast(cast) => replace_column_with_const(&cast.expr, columns).map(|inner| {
            let mut rebuilt = cast.clone();
            rebuilt.expr = Box::new(inner);
            ExprNode::Cast(rebuilt)
        }),
        ExprNode::InList(list) => {
            let inner = replace_column_with_const(&list.expr, columns);
            if inner.is_none() {
                return None;
            }
            let mut rebuilt = list.clone();
            rebuilt.expr = Box::new(inner.unwrap());
            let out = ExprNode::InList(rebuilt);
            Some(try_eval(&out).unwrap_or(out))
        }
        ExprNode::IsNull(is_null) => replace_column_with_const(&is_null.expr, columns)
            .map(|inner| {
                let mut rebuilt = is_null.clone();
                rebuilt.expr = Box::new(inner);
                let out = ExprNode::IsNull(rebuilt);
                Some(try_eval(&out).unwrap_or(out))
            })
            .flatten(),
        ExprNode::Between(between) => {
            let inner = replace_column_with_const(&between.expr, columns);
            let low = replace_column_with_const(&between.low, columns);
            let high = replace_column_with_const(&between.high, columns);
            if inner.is_none() && low.is_none() && high.is_none() {
                return None;
            }
            let mut rebuilt = between.clone();
            if let Some(inner) = inner {
                rebuilt.expr = Box::new(inner);
            }
            if let Some(low) = low {
                rebuilt.low = Box::new(low);
            }
            if let Some(high) = high {
                rebuilt.high = Box::new(high);
            }
            Some(ExprNode::Between(rebuilt))
        }
        ExprNode::Like(like) => {
            // TiDB's `ColumnSubstitute` refuses to replace a column with a
            // constant inside `LIKE` when the column carries a non-binary
            // collation (the pattern literal's connection collation differs),
            // so `b = 'x' AND b LIKE '%y%'` keeps the LIKE for ranger/index
            // filters instead of folding to false (TableDual).
            if let ExprNode::Column(col) = like.expr.as_ref()
                && find(col).is_some_and(|(_, _, _, collation)| collation.is_some())
            {
                return None;
            }
            replace_column_with_const(&like.expr, columns).map(|inner| {
                let mut rebuilt = like.clone();
                rebuilt.expr = Box::new(inner);
                ExprNode::Like(rebuilt)
            })
        }
        ExprNode::Case(case) => {
            let mut changed = false;
            let operand = case
                .operand
                .as_ref()
                .and_then(|operand| replace_column_with_const(operand, columns));
            changed |= operand.is_some();
            let mut when_then = Vec::with_capacity(case.when_then.len());
            for (when, then) in &case.when_then {
                let new_when = replace_column_with_const(when, columns);
                let new_then = replace_column_with_const(then, columns);
                changed |= new_when.is_some() || new_then.is_some();
                when_then.push((
                    new_when.unwrap_or_else(|| when.clone()),
                    new_then.unwrap_or_else(|| then.clone()),
                ));
            }
            let else_expr = case
                .else_expr
                .as_ref()
                .and_then(|else_expr| replace_column_with_const(else_expr, columns));
            changed |= else_expr.is_some();
            if !changed {
                return None;
            }
            let mut rebuilt = case.clone();
            if let Some(operand) = operand {
                rebuilt.operand = Some(Box::new(operand));
            }
            rebuilt.when_then = when_then;
            if let Some(else_expr) = else_expr {
                rebuilt.else_expr = Some(Box::new(else_expr));
            }
            Some(ExprNode::Case(rebuilt))
        }
        ExprNode::Value(_)
        | ExprNode::Exists(_)
        | ExprNode::InSubquery(_)
        | ExprNode::ScalarSubquery(_)
        | ExprNode::QuantifiedCmp(_)
        | ExprNode::Window(_)
        | ExprNode::Row(_) => None,
    }
}

/// Expression-index key texts (`concat(a, b)`) for the tables in scope.
fn indexed_expression_keys(
    select: &SelectStmt,
    is: Option<&InfoSchema>,
    current_db: &str,
) -> Vec<String> {
    let Some(is) = is else {
        return Vec::new();
    };
    let mut keys = Vec::new();
    for table in select.join_tables() {
        let (db, name) = table.qualified(current_db);
        let Some(info) = is.table_by_name(&db, &name) else {
            continue;
        };
        for index in &info.indices {
            for part in &index.columns {
                if let Some(expr) = super::expr_index::part_expr(info, part) {
                    let key = expr.expr_key();
                    if !keys.iter().any(|have| have == &key) {
                        keys.push(key);
                    }
                }
            }
        }
    }
    keys
}

fn expr_contains_key(expr: &ExprNode, keys: &[String]) -> bool {
    let key = expr.expr_key();
    if keys.iter().any(|candidate| *candidate == key) {
        return true;
    }
    match expr {
        ExprNode::Binary(bin) => {
            expr_contains_key(&bin.left, keys) || expr_contains_key(&bin.right, keys)
        }
        ExprNode::Unary(unary) => expr_contains_key(&unary.expr, keys),
        ExprNode::Func(func) => func.args.iter().any(|arg| expr_contains_key(arg, keys)),
        ExprNode::Cast(cast) => expr_contains_key(&cast.expr, keys),
        ExprNode::InList(list) => {
            expr_contains_key(&list.expr, keys)
                || list.list.iter().any(|item| expr_contains_key(item, keys))
        }
        ExprNode::Between(between) => {
            expr_contains_key(&between.expr, keys)
                || expr_contains_key(&between.low, keys)
                || expr_contains_key(&between.high, keys)
        }
        ExprNode::Like(like) => {
            expr_contains_key(&like.expr, keys) || expr_contains_key(&like.pattern, keys)
        }
        ExprNode::IsNull(is_null) => expr_contains_key(&is_null.expr, keys),
        ExprNode::Case(case) => {
            case.operand
                .as_ref()
                .is_some_and(|e| expr_contains_key(e, keys))
                || case
                    .when_then
                    .iter()
                    .any(|(w, t)| expr_contains_key(w, keys) || expr_contains_key(t, keys))
                || case
                    .else_expr
                    .as_ref()
                    .is_some_and(|e| expr_contains_key(e, keys))
        }
        _ => false,
    }
}

/// Apply TiDB `PredicateSimplification` to a CNF conjunct list. Returns
/// `Some(conjuncts)` when anything changed.
fn simplify_predicates(
    select: &SelectStmt,
    is: Option<&InfoSchema>,
    current_db: &str,
    propagate: bool,
    mut preds: Vec<ExprNode>,
) -> Option<Vec<ExprNode>> {
    let mut changed = false;
    // Constants available for TiDB `PropagateConstant`. They are collected from
    // the statement's own predicates, before simplification: an equality that
    // IN-list pruning derives (`in(col, a, b) + col < c` -> `eq(col, a)`) is
    // not propagated again, so the bound predicate that pruned the list stays
    // in the plan exactly as TiDB renders it.
    let columns: Vec<(Option<String>, String, Datum, Option<String>)> = preds
        .iter()
        .filter_map(qualified_column_const)
        .filter(|(_, _, value)| !value.is_null())
        // TiDB `validEqualCond` only propagates `col = const` when the literal
        // uses the column's collation. A string literal carries the connection
        // collation, never the `binary` one of a `VARBINARY` column, so
        // `a = 'a' AND (a > 'a' OR …)` keeps its OR in TiDB.
        .filter(|(table, name, value)| {
            !(is_string_datum(value)
                && (binary_string_column_parts(select, table.as_deref(), name, is, current_db)
                    || enum_set_column_parts(
                        select,
                        table.as_deref(),
                        name,
                        is,
                        current_db,
                    )))
        })
        .map(|(table, name, value)| {
            // `column_collation` only reports collations that affect
            // comparison (`utf8mb4_general_ci`, …), not binary ones.
            let collation = column_collation(Some(select), table.as_deref(), &name, is, current_db);
            (table, name, value, collation)
        })
        .collect();
    let binary_col = |column: &sealdb_parser::ast::expressions::ColumnNameExpr| {
        binary_string_column(select, column, is, current_db)
    };
    loop {
        let before = preds.len();
        changed |= merge_in_and_not_equal(&mut preds);
        changed |= prune_in_list_by_scalars(&mut preds, None);
        changed |= prune_empty_or_branches(&mut preds, &binary_col);
        // A branch/condition may have collapsed to a literal `false`.
        if preds.iter().any(|pred| constant_is(pred, false)) {
            return Some(vec![ExprNode::Value(ValueExpr {
                datum: Datum::I64(0),
            })]);
        }
        if preds.len() == before {
            break;
        }
    }
    // TiDB `PropagateConstant`: `col = const` elsewhere in the same block
    // substitutes the column, letting IN-lists and contradicting ranges fold.
    if propagate && !columns.is_empty() {
        let indexed_exprs = indexed_expression_keys(select, is, current_db);
        let mut out = Vec::with_capacity(preds.len());
        for pred in preds {
            // The equality that introduced the constant stays as written.
            if qualified_column_const(&pred).is_some() {
                out.push(pred);
                continue;
            }
            if pred.has_subquery() {
                out.push(pred);
                continue;
            }
            // TiDB's ranger still needs the expression key's original columns:
            // substituting `a = 'x'` into `concat(a, b)` would hide the
            // expression-index match (`concat(a, b) LIKE ...`).
            if !indexed_exprs.is_empty() && expr_contains_key(&pred, &indexed_exprs) {
                out.push(pred);
                continue;
            }
            match replace_column_with_const(&pred, &columns) {
                Some(replaced) => {
                    changed = true;
                    if constant_is(&replaced, true) {
                        continue;
                    }
                    if constant_is(&replaced, false) {
                        return Some(vec![ExprNode::Value(ValueExpr {
                            datum: Datum::I64(0),
                        })]);
                    }
                    out.push(replaced);
                }
                None => out.push(pred),
            }
        }
        preds = out;
    }
    if changed { Some(preds) } else { None }
}

/// Fold a select statement's select list and filters. Returns `None` when the
/// statement is unchanged.
pub fn fold_constant_select(
    select: &SelectStmt,
    is: Option<&InfoSchema>,
    current_db: &str,
) -> Option<SelectStmt> {
    fold_constant_select_opts(select, is, current_db, true)
}

/// `propagate` runs TiDB `PropagateConstant` over the CNF block. A re-fold pass
/// disables it: an equality that IN-list pruning derived is not fed back into
/// the bound that did the pruning, so `col < v AND col IN (a, b)` keeps the
/// `eq(col, a)` next to `lt(col, v)` exactly as TiDB plans it.
pub fn fold_constant_select_opts(
    select: &SelectStmt,
    is: Option<&InfoSchema>,
    current_db: &str,
    propagate: bool,
) -> Option<SelectStmt> {
    let mut changed = false;

    // Inspection / cluster memtable extractors absorb contradictory equalities
    // into `skip_inspection` / `skip_request` on MemTableScan — do not collapse
    // those conflicts to `0` during constant fold.
    let keep_conflict_for_extractor = select.from.as_ref().is_some_and(|from| {
        let name = from.resolve_name().to_ascii_lowercase();
        matches!(
            name.as_str(),
            "inspection_result"
                | "inspection_rules"
                | "inspection_summary"
                | "statistics"
                | "tables"
                | "key_column_usage"
                | "referential_constraints"
                | "columns"
                | "schemata"
        )
    });
    let collapse_conflicts = !keep_conflict_for_extractor;
    let fold_ctx = FoldCtx {
        select: Some(select),
        is,
        current_db,
    };

    let fields = select
        .fields
        .iter()
        .map(
            |field| match fold_constants_opts(&field.expr, collapse_conflicts, fold_ctx) {
                Some(expr) => {
                    changed = true;
                    let mut out = field.clone();
                    out.expr = expr;
                    out
                }
                None => field.clone(),
            },
        )
        .collect::<Vec<_>>();

    let fold_filter = |filter: &Option<ExprNode>, changed: &mut bool| match filter {
        Some(expr) => {
            let (mut folded, did_fold) =
                match fold_constants_opts(expr, collapse_conflicts, fold_ctx) {
                    Some(folded) => (folded, true),
                    None => (expr.clone(), false),
                };
            // In a WHERE clause `expr AND NULL` can never be TRUE for any row
            // (even under outer joins), so the whole filter folds to NULL and
            // the planner emits `TableDual` instead of leaving a NULL residual
            // Selection that pushdown can strand below an index merge.
            let folded_null_and = matches!(
                &folded,
                ExprNode::Binary(b) if b.op == sealdb_parser::opcode::Op::LogicAnd
            ) && folded
                .split_cnf_all()
                .iter()
                .any(|conjunct| matches!(conjunct, ExprNode::Value(v) if v.datum.is_null()));
            if folded_null_and {
                folded = ExprNode::Value(ValueExpr { datum: Datum::Null });
            }
            // `WHERE <true>` is not a filter at all (including a constant `1`
            // already produced by an earlier rewrite); a false/`NULL`
            // predicate stays so the planner can prune to `TableDual`.
            match &folded {
                ExprNode::Value(v) if !v.datum.is_null() && truthy(&v.datum) == Some(true) => {
                    *changed = true;
                    None
                }
                _ => {
                    if did_fold || folded_null_and {
                        *changed = true;
                    }
                    Some(folded)
                }
            }
        }
        None => None,
    };
    let selection = fold_filter(&select.selection, &mut changed);
    // TiDB `PredicateSimplification`: conflicting constant equalities on one
    // column (`a = 1 AND a = 2`) or contradictory ranges (`a > 2 AND a < 1`)
    // are unsatisfiable, so the WHERE folds to `0` and the plan is a
    // zero-row `TableDual` (unless a memtable extractor needs the conflict
    // for `skip_request` / `skip_inspection`).
    let selection = match selection {
        Some(expr)
            if collapse_conflicts
                && (has_conflicting_equalities(&expr, Some(select), is, current_db)
                    || (!from_is_partitioned(select, is, current_db)
                        && has_conflicting_ranges(&expr))) =>
        {
            changed = true;
            Some(ExprNode::Value(ValueExpr {
                datum: Datum::I64(0),
            }))
        }
        Some(expr) => {
            // Deduplicate identical CNF conjuncts (`a = 1 AND a = 1` → `a = 1`).
            let mut seen = Vec::new();
            let mut uniq = Vec::new();
            let mut deduped = false;
            for conjunct in expr.split_cnf_all() {
                let key = format!("{conjunct:?}");
                if seen.iter().any(|s: &String| s == &key) {
                    deduped = true;
                    continue;
                }
                seen.push(key);
                uniq.push(conjunct);
            }
            // TiDB `PredicateSimplification` (IN/`<>` intersection, empty OR
            // branch pruning) and `PropagateConstant` (an equality elsewhere in
            // the same block substitutes its column) both feed the same plan
            // shape, so run them as one pass.
            let simplified = simplify_predicates(select, is, current_db, propagate, uniq.clone());
            let (conjuncts, simplified) = match simplified {
                Some(conjuncts) => (conjuncts, true),
                None => (uniq, false),
            };
            // TiDB `FoldConstant` drops a constant-true CNF item: `a = 1 AND 1`
            // keeps only `a = 1`, and `WHERE pi()` is no filter at all.
            let before = if std::env::var("SEALDB_NO_FOLD_PRUNE").is_ok() {
                0
            } else {
                conjuncts.len()
            };
            let conjuncts: Vec<ExprNode> = conjuncts
                .into_iter()
                .filter(|conjunct| {
                    !matches!(conjunct, ExprNode::Value(value)
                        if !value.datum.is_null() && truthy(&value.datum) == Some(true))
                })
                .collect();
            let pruned = conjuncts.len() != before;
            if deduped || simplified || pruned {
                changed = true;
                ExprNode::compose_cnf(conjuncts)
            } else {
                Some(expr)
            }
        }
        other => other,
    };
    let having = fold_filter(&select.having, &mut changed);

    // Fold join ON predicates too (`ON t1.a = 1 OR (t1.a = 2 AND t1.a = 3)`
    // → `or(eq(t1.a, 1), 0)`), matching TiDB's FoldConstant over the join.
    let joins: Vec<_> = select
        .joins
        .iter()
        .map(
            |join| match fold_constants_opts(&join.on, collapse_conflicts, fold_ctx) {
                Some(on) => {
                    changed = true;
                    let mut out = join.clone();
                    out.on = on;
                    out
                }
                None => join.clone(),
            },
        )
        .collect();

    if !changed {
        return None;
    }
    let mut out = select.clone();
    out.fields = fields;
    out.selection = selection;
    out.having = having;
    out.joins = joins;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fold_sql(sql: &str) -> SelectStmt {
        let parser = sealdb_parser::Parser::new();
        let stmt = parser.parse_one_stmt(sql).expect("parse");
        let sealdb_parser::ast::Statement::Select(select) = stmt else {
            panic!("expected select");
        };
        fold_constant_select(&select, None, "").expect("changed")
    }

    fn first_expr(select: &SelectStmt) -> &ExprNode {
        &select.fields[0].expr
    }

    #[test]
    fn folds_ifnull_with_null_first_arg() {
        let select = fold_sql("select ifnull(null, a) from t");
        assert!(matches!(first_expr(&select), ExprNode::Column(c) if c.name == "a"));
    }

    #[test]
    fn folds_decided_if_branch() {
        let select = fold_sql("select if(10, a, b) from t");
        assert!(matches!(first_expr(&select), ExprNode::Column(c) if c.name == "a"));
        let select = fold_sql("select if(0, a, b) from t");
        assert!(matches!(first_expr(&select), ExprNode::Column(c) if c.name == "b"));
    }

    #[test]
    fn folds_constant_arithmetic() {
        let select = fold_sql("select 1 + 2 * 3");
        assert!(matches!(first_expr(&select), ExprNode::Value(v) if v.datum == Datum::I64(7)));
    }

    #[test]
    fn keeps_volatile_functions() {
        let parser = sealdb_parser::Parser::new();
        let stmt = parser.parse_one_stmt("select now(), rand()").unwrap();
        let sealdb_parser::ast::Statement::Select(select) = stmt else {
            panic!();
        };
        assert!(fold_constant_select(&select, None, "").is_none());
    }

    #[test]
    fn drops_true_filter_and_keeps_false_one() {
        assert!(fold_sql("select a from t where 1 = 1").selection.is_none());
        let select = fold_sql("select a from t where 1 = 0");
        assert!(matches!(
            select.selection,
            Some(ExprNode::Value(v)) if v.datum == Datum::I64(0)
        ));
    }

    #[test]
    fn same_column_different_aliases_not_conflicting() {
        let parser = sealdb_parser::Parser::new();
        let sql = "select * from t q, t q1 where q.a = 1 and q1.a = 2";
        let stmt = parser.parse_one_stmt(sql).expect("parse");
        let sealdb_parser::ast::Statement::Select(select) = stmt else {
            panic!("expected select");
        };
        let sel = select.selection.as_ref().expect("where");
        assert!(
            !has_conflicting_equalities(sel, Some(&select), None, ""),
            "equalities must keep table qualifiers"
        );
        assert!(
            !has_conflicting_ranges(sel),
            "ranges must keep table qualifiers; got conflict on {sel:?}"
        );
        // Fold may still rewrite other things, but must not collapse WHERE to 0.
        if let Some(folded) = fold_constant_select(&select, None, "") {
            assert!(
                !matches!(
                    folded.selection,
                    Some(ExprNode::Value(ref v)) if v.datum == Datum::I64(0)
                ),
                "must not Dual-fold cross-alias equalities: {:?}",
                folded.selection
            );
        }
    }

    #[test]
    fn same_alias_conflicting_ranges_still_fold() {
        let parser = sealdb_parser::Parser::new();
        let sql = "select * from t where a > 2 and a < 1";
        let stmt = parser.parse_one_stmt(sql).expect("parse");
        let sealdb_parser::ast::Statement::Select(select) = stmt else {
            panic!("expected select");
        };
        let sel = select.selection.as_ref().expect("where");
        assert!(has_conflicting_ranges(sel));
    }

    #[test]
    fn cte_self_join_equal_consts_not_dual() {
        let parser = sealdb_parser::Parser::new();
        let sql = "with q as (select * from t1) \
                   select /*+ merge(q) no_merge(q1) */ * from q, q q1 \
                   where q.a=1 and q1.a=2";
        let stmt = parser.parse_one_stmt(sql).expect("parse");
        let sealdb_parser::ast::Statement::Select(select) = stmt else {
            panic!("expected select");
        };
        let sel = select.selection.as_ref().expect("where");
        eprintln!("selection={sel:?}");
        assert!(!has_conflicting_equalities(sel, Some(&select), None, ""));
        assert!(!has_conflicting_ranges(sel), "ranges conflict on {sel:?}");
        if let Some(folded) = fold_constant_select(&select, None, "") {
            eprintln!("folded.selection={:?}", folded.selection);
            assert!(
                !matches!(
                    folded.selection,
                    Some(ExprNode::Value(ref v)) if v.datum == Datum::I64(0)
                ),
                "CTE self-join must not Dual-fold"
            );
        }
    }
}
