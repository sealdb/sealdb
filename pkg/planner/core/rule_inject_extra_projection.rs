//! TiDB `rule_inject_extra_projection.go` — inject Projection under Sort/TopN
//! when ORDER BY contains scalar functions (`rand()`, `abs(rand())+1`, …),
//! and drop constant ORDER BY items (`abs(2)`).

use super::physical_plans::{ExplainMeta, PhysicalPlan};
use sealdb_infoschema::InfoSchema;
use sealdb_parser::ast::expressions::ExprNode;
use sealdb_parser::ast::{SelectStmt, TableName};
use sealdb_parser::opcode::Op;

/// True when every ORDER BY item folds to a constant (no columns / non-deterministic funcs).
pub fn order_by_all_constant(select: &SelectStmt) -> bool {
    !select.order_by.is_empty()
        && select.order_by.iter().all(|item| {
            is_const_order_expr(&item.expr) || aliases_constant_expr(select, &item.expr)
        })
}

/// TiDB resolves `ORDER BY <alias>` to the select-list expression before it
/// drops a constant sort: `select 1 as a from dual order by a limit 1` sorts by
/// `1`, so it keeps `Projection → TableDual` only.
fn aliases_constant_expr(select: &SelectStmt, expr: &ExprNode) -> bool {
    let ExprNode::Column(col) = expr else {
        return false;
    };
    select
        .fields
        .iter()
        .find(|field| {
            field
                .as_name
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(&col.name))
        })
        .is_some_and(|field| is_const_expr(&field.expr))
}

/// True when any ORDER BY item is a scalar function (not a bare column or
/// select-list ordinal — ordinals sort by output position in SortExec).
pub fn order_by_has_scalar_func(select: &SelectStmt) -> bool {
    select
        .order_by
        .iter()
        .any(|item| !matches!(item.expr, ExprNode::Column(_)) && !is_order_by_ordinal(&item.expr))
}

/// True when an ORDER BY column name aliases a computed SELECT-list expression.
pub fn order_by_has_alias_scalar(select: &SelectStmt) -> bool {
    select
        .order_by
        .iter()
        .any(|item| alias_scalar_expr(select, &item.expr).is_some())
}

/// Resolve an ORDER BY name that aliases a computed SELECT-list expression.
fn alias_scalar_expr<'a>(select: &'a SelectStmt, expr: &ExprNode) -> Option<&'a ExprNode> {
    let ExprNode::Column(col) = expr else {
        return None;
    };
    let field = select.fields.iter().find(|field| {
        let name = field
            .as_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(field.orig_text.as_deref());
        name.is_some_and(|name| name.eq_ignore_ascii_case(&col.name))
    })?;
    match &field.expr {
        ExprNode::Func(_) | ExprNode::Binary(_) | ExprNode::Unary(_) | ExprNode::Cast(_) => {
            Some(&field.expr)
        }
        _ => None,
    }
}

/// InjectProjBelowSort: Projection(select cols) → Sort(Column#N) →
/// Projection(select cols, expr→Column#N) → child. With `limit` (offset 0) the
/// Sort becomes a `TopN` and the scan carries the pushed cop `TopN`.
pub fn inject_proj_below_sort(
    mut child: PhysicalPlan,
    select: &SelectStmt,
    is: Option<&InfoSchema>,
    current_db: &str,
    limit: Option<(u64, u64)>,
) -> PhysicalPlan {
    if select
        .order_by
        .iter()
        .any(|item| alias_scalar_expr(select, &item.expr).is_some())
    {
        return inject_proj_below_sort_alias(child, select, is, current_db, limit);
    }
    let table = select
        .from
        .as_ref()
        .map(|t| t.physical.as_deref().unwrap_or(t.name.as_str()))
        .unwrap_or("dual");
    // TiDB `ExplainInfo` qualifies column refs with the physical table, e.g.
    // `executor__aggregate.t.i`; `select.` is only the fallback when the
    // current database name is unknown.
    let prefix = if current_db.is_empty() {
        format!("select.{table}.")
    } else {
        format!("{current_db}.{table}.")
    };
    let star_columns = star_table_columns(select, is, current_db);
    let field_exprs = |fields: &[sealdb_parser::ast::SelectField]| -> Vec<String> {
        let mut out = Vec::new();
        for f in fields {
            match star_field_columns(&f.expr, star_columns.as_deref()) {
                Some(columns) => out.extend(columns.iter().map(|col| format!("{prefix}{col}"))),
                None => out.push(explain_select_field(&prefix, &f.expr)),
            }
        }
        out
    };
    let col_id = next_order_column_id(select, is, current_db);
    let mut bottom_exprs: Vec<String> = field_exprs(&select.fields);
    let mut by_parts = Vec::new();
    let mut cop_by_parts = Vec::new();
    let mut next_id = col_id;
    for item in &select.order_by {
        if matches!(item.expr, ExprNode::Column(_)) {
            by_parts.push(explain_select_field(&prefix, &item.expr));
            cop_by_parts.push(explain_select_field(&prefix, &item.expr));
            continue;
        }
        let expr_info = explain_scalar_expr(&prefix, &item.expr);
        cop_by_parts.push(expr_info.clone());
        bottom_exprs.push(format!("{expr_info}->Column#{next_id}"));
        by_parts.push(format!("Column#{next_id}"));
        next_id += 1;
    }
    if let Some((0, count)) = limit
        && let PhysicalPlan::TableReader {
            table,
            partitions,
            row_count,
            keep_order,
            pushed,
            explain_meta:
                explain_meta @ ExplainMeta {
                    partition_access,
                    range_scan: _,
                    filtered_est: filter_est,
                    stats_pseudo,
                    ..
                },
        } = &child
        && pushed.is_none()
        && explain_meta.topn_push.is_none()
    {
        // TiDB pushes the `TopN` into the cop task as well; the reader keeps
        // the structured metadata so EXPLAIN prints `data:TopN` with the cop
        // sort key.
        let mut reader_meta = explain_meta.clone();
        reader_meta.topn_push = Some(super::physical_plans::TopnPushMeta {
            by_info: Some(cop_by_parts.join(", ")),
            offset: 0,
            count,
            selection_est: *row_count,
            selection: String::new(),
        });
        child = PhysicalPlan::TableReader {
            table: table.clone(),
            partitions: partitions.clone(),
            row_count: *row_count,
            keep_order: *keep_order,
            pushed: None,
            explain_meta: ExplainMeta {
                partition_access: partition_access.clone(),
                partition_names: explain_meta.partition_names.clone(),
                filtered_est: *filter_est,
                stats_pseudo: *stats_pseudo,
                ..reader_meta
            },
        };
    }
    let bottom = PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: None,
            ..Default::default()
        },
        exprs: bottom_exprs,
        child: Box::new(child),
    };
    let sorted = match limit {
        Some((0, count)) => PhysicalPlan::TopN {
            child: Box::new(bottom),
            explain_meta: ExplainMeta {
                info: Some(by_parts.join(", ")),
                ..Default::default()
            },
            offset: 0,
            count,
        },
        _ => PhysicalPlan::Sort {
            child: Box::new(bottom),
            explain_meta: ExplainMeta {
                info: Some(by_parts.join(", ")),
                ..Default::default()
            },
        },
    };
    let top_exprs: Vec<String> = field_exprs(&select.fields);
    PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: None,
            ..Default::default()
        },
        exprs: top_exprs,
        child: Box::new(sorted),
    }
}

/// TiDB `InjectProjBelowSort` shape for `ORDER BY <select expression alias>`:
/// Projection(out) → Projection(needed cols) → TopN(Column#N) →
/// Projection(needed cols, expr→Column#N) → child.
fn inject_proj_below_sort_alias(
    child: PhysicalPlan,
    select: &SelectStmt,
    is: Option<&InfoSchema>,
    current_db: &str,
    limit: Option<(u64, u64)>,
) -> PhysicalPlan {
    let table = select
        .from
        .as_ref()
        .map(|t| t.physical.as_deref().unwrap_or(t.name.as_str()))
        .unwrap_or("dual");
    let prefix = if current_db.is_empty() {
        format!("select.{table}.")
    } else {
        format!("{current_db}.{table}.")
    };
    let star_columns = star_table_columns(select, is, current_db);
    let next_id = next_order_column_id(select, is, current_db);
    let mut expr_id = next_id;
    let mut top_exprs = Vec::new();
    for field in &select.fields {
        if let Some(columns) = star_field_columns(&field.expr, star_columns.as_deref()) {
            top_exprs.extend(columns.iter().map(|col| format!("{prefix}{col}")));
        } else if let ExprNode::Column(col) = &field.expr {
            top_exprs.push(format!("{prefix}{}", col.name));
        } else {
            top_exprs.push(format!(
                "{}->Column#{expr_id}",
                explain_scalar_expr(&prefix, &field.expr)
            ));
            expr_id += 1;
        }
    }
    let mut inner_exprs: Vec<String> = Vec::new();
    let mut add_inner = |name: &str| {
        let item = format!("{prefix}{name}");
        if !inner_exprs.contains(&item) {
            inner_exprs.push(item);
        }
    };
    for field in &select.fields {
        if let Some(columns) = star_field_columns(&field.expr, star_columns.as_deref()) {
            for col in &columns {
                add_inner(col);
            }
        } else if let ExprNode::Column(col) = &field.expr {
            add_inner(&col.name);
        } else {
            for (_, name) in field.expr.referenced_columns() {
                add_inner(&name);
            }
        }
    }
    for item in &select.order_by {
        let resolved = alias_scalar_expr(select, &item.expr).unwrap_or(&item.expr);
        for (_, name) in resolved.referenced_columns() {
            add_inner(&name);
        }
    }
    let mut bottom_exprs = inner_exprs.clone();
    let mut by_parts = Vec::new();
    let mut cop_by_parts = Vec::new();
    let mut sort_id = expr_id;
    for item in &select.order_by {
        if let Some(resolved) = alias_scalar_expr(select, &item.expr) {
            let expr_info = explain_scalar_expr(&prefix, resolved);
            cop_by_parts.push(expr_info.clone());
            bottom_exprs.push(format!("{expr_info}->Column#{sort_id}"));
            by_parts.push(format!("Column#{sort_id}"));
            sort_id += 1;
        } else if let ExprNode::Column(col) = &item.expr {
            let info = format!("{prefix}{}", col.name);
            cop_by_parts.push(info.clone());
            by_parts.push(info);
        } else {
            let expr_info = explain_scalar_expr(&prefix, &item.expr);
            cop_by_parts.push(expr_info.clone());
            bottom_exprs.push(format!("{expr_info}->Column#{sort_id}"));
            by_parts.push(format!("Column#{sort_id}"));
            sort_id += 1;
        }
    }
    let bottom = PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: None,
            ..Default::default()
        },
        exprs: bottom_exprs,
        child: Box::new(child),
    };
    let sorted = match limit {
        Some((0, count)) => PhysicalPlan::TopN {
            child: Box::new(bottom),
            explain_meta: ExplainMeta {
                info: Some(by_parts.join(", ")),
                ..Default::default()
            },
            offset: 0,
            count,
        },
        _ => PhysicalPlan::Sort {
            child: Box::new(bottom),
            explain_meta: ExplainMeta {
                info: Some(by_parts.join(", ")),
                ..Default::default()
            },
        },
    };
    let prune = PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: None,
            ..Default::default()
        },
        exprs: inner_exprs,
        child: Box::new(sorted),
    };
    PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: None,
            ..Default::default()
        },
        exprs: top_exprs,
        child: Box::new(prune),
    }
}

/// TiDB NominalSort projection pair (`Projection → Projection → child`) when
/// the `Sort` itself is eliminated by an ordered child (e.g. `MergeJoin` over
/// monotonic linear `ORDER BY` expressions like `t1.a + 1` or `-t1.a`).
pub fn inject_proj_nominal_sort(
    child: PhysicalPlan,
    select: &SelectStmt,
    is: Option<&InfoSchema>,
    current_db: &str,
) -> PhysicalPlan {
    let table = select
        .from
        .as_ref()
        .map(|t| t.physical.as_deref().unwrap_or(t.name.as_str()))
        .unwrap_or("dual");
    let prefix = if current_db.is_empty() {
        format!("select.{table}.")
    } else {
        format!("{current_db}.{table}.")
    };
    let star_columns = star_table_columns(select, is, current_db);
    let field_exprs = |fields: &[sealdb_parser::ast::SelectField]| -> Vec<String> {
        let mut out = Vec::new();
        for f in fields {
            match star_field_columns(&f.expr, star_columns.as_deref()) {
                Some(columns) => out.extend(columns.iter().map(|col| format!("{prefix}{col}"))),
                None => out.push(explain_select_field(&prefix, &f.expr)),
            }
        }
        out
    };
    let mut bottom_exprs: Vec<String> = field_exprs(&select.fields);
    let mut next_id = next_order_column_id(select, is, current_db);
    for item in &select.order_by {
        if matches!(item.expr, ExprNode::Column(_)) {
            continue;
        }
        let expr_info = explain_scalar_expr(&prefix, &item.expr);
        bottom_exprs.push(format!("{expr_info}->Column#{next_id}"));
        next_id += 1;
    }
    let bottom = PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: None,
            ..Default::default()
        },
        exprs: bottom_exprs,
        child: Box::new(child),
    };
    let top_exprs: Vec<String> = field_exprs(&select.fields);
    PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: None,
            ..Default::default()
        },
        exprs: top_exprs,
        child: Box::new(bottom),
    }
}

/// Columns of the single FROM table, for expanding a `*` select field the way
/// TiDB's `Projection` explain input does.
fn star_table_columns(
    select: &SelectStmt,
    is: Option<&InfoSchema>,
    current_db: &str,
) -> Option<Vec<String>> {
    if !select.joins.is_empty() {
        return None;
    }
    let from = select.from.as_ref()?;
    let schema = from
        .schema
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(current_db);
    let info = is?.table_by_name(schema, &from.name)?;
    Some(
        info.columns
            .iter()
            .map(|c| c.name.o().to_string())
            .collect(),
    )
}

/// `*` / `t.*` → the FROM table's columns; other expressions → `None`.
fn star_field_columns(expr: &ExprNode, columns: Option<&[String]>) -> Option<Vec<String>> {
    let columns = columns?;
    match expr {
        ExprNode::Value(v) => match &v.datum {
            sealdb_types::Datum::Bytes(bytes) if bytes == b"*" => Some(columns.to_vec()),
            _ => None,
        },
        ExprNode::Column(col) if col.name == "*" => Some(columns.to_vec()),
        _ => None,
    }
}

fn next_order_column_id(select: &SelectStmt, is: Option<&InfoSchema>, current_db: &str) -> usize {
    // TiDB AllocPlanColumnID after table cols + handle for each FROM/JOIN table:
    // t(a,b) → Column#4; t t1, t t2 → 1 + 3 + 3 = Column#7.
    let mut next = 1usize;
    let mut found = false;
    if let Some(from) = &select.from
        && let Some((n, extra_handle)) = table_column_count(from, is, current_db)
    {
        next += n + usize::from(extra_handle);
        found = true;
    }
    for j in &select.joins {
        if let Some((n, extra_handle)) = table_column_count(&j.right, is, current_db) {
            next += n + usize::from(extra_handle);
            found = true;
        }
    }
    if found { next } else { 4 }
}

/// `(column count, has hidden handle column)` for a table factor. Clustered
/// primary keys are stored in the row itself and add no plan column.
fn table_column_count(
    from: &TableName,
    is: Option<&InfoSchema>,
    current_db: &str,
) -> Option<(usize, bool)> {
    let schema = from
        .schema
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(current_db);
    let phys = from.physical.as_deref().unwrap_or(&from.name);
    is.and_then(|is| is.table_by_name(schema, phys))
        .map(|info| {
            (
                info.columns.len(),
                !(info.pk_is_handle || info.common_handle),
            )
        })
}

fn explain_select_field(prefix: &str, expr: &ExprNode) -> String {
    match expr {
        ExprNode::Column(col) => format!("{prefix}{}", col.name),
        other => explain_scalar_expr(prefix, other),
    }
}

/// TiDB ScalarFunction ExplainInfo: `plus(abs(rand()), 1)`, `rand()`, …
fn explain_scalar_expr(prefix: &str, expr: &ExprNode) -> String {
    match expr {
        ExprNode::Column(col) => format!("{prefix}{}", col.name),
        ExprNode::Value(v) => match &v.datum {
            sealdb_types::Datum::Null => "<nil>".into(),
            sealdb_types::Datum::I64(n) => n.to_string(),
            sealdb_types::Datum::U64(n) => n.to_string(),
            sealdb_types::Datum::F64(n) => n.to_string(),
            _ => expr.restore_string(),
        },
        ExprNode::Func(f) => {
            let args: Vec<String> = f
                .args
                .iter()
                .map(|a| explain_scalar_expr(prefix, a))
                .collect();
            format!("{}({})", f.name.to_ascii_lowercase(), args.join(", "))
        }
        ExprNode::Binary(bin) => {
            let op = match bin.op {
                Op::Plus => "plus",
                Op::Minus => "minus",
                Op::Mul => "mul",
                Op::Div => "div",
                Op::IntDiv => "intdiv",
                Op::Mod => "mod",
                Op::Eq => "eq",
                Op::Ne => "ne",
                Op::Lt => "lt",
                Op::Le => "le",
                Op::Gt => "gt",
                Op::Ge => "ge",
                Op::LogicAnd => "and",
                Op::LogicOr => "or",
                _ => return expr.restore_string(),
            };
            format!(
                "{op}({}, {})",
                explain_scalar_expr(prefix, &bin.left),
                explain_scalar_expr(prefix, &bin.right)
            )
        }
        ExprNode::Unary(u) => match u.op {
            Op::UnaryMinus => format!("unaryminus({})", explain_scalar_expr(prefix, &u.expr)),
            Op::BitNeg => format!("bitneg({})", explain_scalar_expr(prefix, &u.expr)),
            Op::Not | Op::Not2 => format!("not({})", explain_scalar_expr(prefix, &u.expr)),
            _ => expr.restore_string(),
        },
        other => other.restore_string(),
    }
}

/// MySQL/TiDB `ORDER BY n` — 1-based select-list ordinal, not a foldable const.
fn is_order_by_ordinal(expr: &ExprNode) -> bool {
    match expr {
        ExprNode::Value(v) => match &v.datum {
            sealdb_types::Datum::I64(n) => *n > 0,
            sealdb_types::Datum::U64(n) => *n > 0,
            _ => false,
        },
        _ => false,
    }
}

fn is_const_order_expr(expr: &ExprNode) -> bool {
    // Ordinals sort by output position; do not elide Sort (`ORDER BY 1, 2`).
    if is_order_by_ordinal(expr) {
        return false;
    }
    is_const_expr(expr)
}

/// A foldable constant expression. Inside a function/composite ORDER BY item a
/// numeric literal is a value (`abs(2)`), not a select-list ordinal.
fn is_const_expr(expr: &ExprNode) -> bool {
    match expr {
        ExprNode::Value(_) => true,
        ExprNode::Column(_) => false,
        ExprNode::Func(f) => {
            if is_non_deterministic_func(&f.name) || is_aggregate_function(&f.name) {
                return false;
            }
            f.args.iter().all(is_const_expr)
        }
        ExprNode::Binary(bin) => is_const_expr(&bin.left) && is_const_expr(&bin.right),
        ExprNode::Unary(u) => is_const_expr(&u.expr),
        ExprNode::Cast(c) => is_const_expr(&c.expr),
        _ => false,
    }
}

/// Aggregate functions are not foldable constants even when every argument is
/// a literal (`ORDER BY c` where `c` aliases `count(1)` must still sort).
fn is_aggregate_function(name: &str) -> bool {
    matches!(
        name.to_ascii_uppercase().as_str(),
        "COUNT"
            | "SUM"
            | "AVG"
            | "MIN"
            | "MAX"
            | "GROUP_CONCAT"
            | "BIT_AND"
            | "BIT_OR"
            | "BIT_XOR"
            | "APPROX_COUNT_DISTINCT"
            | "VAR_POP"
            | "VAR_SAMP"
            | "VARIANCE"
            | "STD"
            | "STDDEV"
            | "STDDEV_POP"
            | "STDDEV_SAMP"
            | "JSON_ARRAYAGG"
            | "JSON_OBJECTAGG"
            | "ANY_VALUE"
            | "APPROX_PERCENTILE"
    )
}

fn is_non_deterministic_func(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "rand"
            | "random"
            | "uuid"
            | "sleep"
            | "sysdate"
            | "now"
            | "current_timestamp"
            | "current_time"
            | "current_date"
            | "unix_timestamp"
            | "connection_id"
    )
}
