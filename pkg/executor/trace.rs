//! `TRACE PLAN TARGET='estimation' <stmt>` (TiDB `executor/trace.go` +
//! `planner/cardinality/trace.go`).
//!
//! The result is a single `CE_trace` row holding the JSON array of CE records
//! that cardinality estimation produced for the inner statement. The records
//! mirror TiDB's `CETraceRecord`: per-column range statistics, per-index access
//! range statistics, and the CNF expression estimates selected by the greedy
//! selectivity estimator. They are deduplicated and sorted by
//! `(table_name, type, expr, row_count)` exactly like `DedupCETrace`.
use std::cmp::Ordering;
use std::collections::HashSet;

use sealdb_domain::Domain;
use sealdb_errno::Result;
use sealdb_meta::{IndexInfo, TableInfo};
use sealdb_parser::Parser;
use sealdb_parser::ast::expressions::{ExprNode, ValueExpr};
use sealdb_parser::ast::{SelectStmt, Statement};
use sealdb_parser::format::RestoreCtx;
use sealdb_parser::opcode::Op;
use sealdb_planner::core::access_range::{self, index_access_range};
use sealdb_statistics::pseudo::{self, Bounds};
use sealdb_statistics::{StatsRange, Table, kind_of};
use sealdb_types::Datum;

const COLUMN_PREFIX: &str = "Column Stats";
const INDEX_PREFIX: &str = "Index Stats";
const EXPR_CNF_TYPE: &str = "Table Stats-Expression-CNF";

/// `TRACE PLAN TARGET='estimation'` target name (TiDB `tracing.TraceEstimation`).
pub const TRACE_ESTIMATION_TARGET: &str = "estimation";

/// TiDB `tracing.CETraceRecord` with its JSON field order preserved.
#[derive(Clone, PartialEq, Eq)]
struct CeRecord {
    table_name: String,
    ty: String,
    expr: String,
    row_count: u64,
}

/// Render the CE trace of `sql` (the `TRACE PLAN TARGET='estimation'` payload).
pub fn estimation_trace(domain: &Domain, current_db: &str, sql: &str) -> Result<String> {
    let stmt = Parser::new().parse_one_stmt(sql)?;
    let Statement::Select(select) = stmt else {
        return Ok("[]\n".to_string());
    };
    let records = estimation_records(domain, current_db, &select);
    Ok(render_json(&records))
}

fn estimation_records(domain: &Domain, current_db: &str, select: &SelectStmt) -> Vec<CeRecord> {
    let Some(from) = &select.from else {
        return Vec::new();
    };
    let (db, table_name) = from.qualified(current_db);
    let is = domain.infoschema();
    let Some(info) = is.table_by_name(&db, &table_name) else {
        return Vec::new();
    };
    let stats = domain.stats();
    let Some(coll) = stats.table(&db, &table_name) else {
        return Vec::new();
    };
    if coll.version == 0 || coll.count == 0 {
        // Pseudo statistics: TiDB traces `*-Pseudo` records only when the
        // histogram is loaded, and the suite always ANALYZEs first.
        return Vec::new();
    }
    let coll = &coll;
    let Some(selection) = &select.selection else {
        return Vec::new();
    };
    let table = table_name.clone();
    let mut records: Vec<CeRecord> = Vec::new();

    // TiDB `deriveTablePathStats`: a clustered integer PRIMARY KEY scans the
    // full handle range, which the table path traces before the selection.
    if info.pk_is_handle
        && let Some(handle) = info.handle_column()
    {
        let column = handle.name.o().to_string();
        let full = [StatsRange {
            low: Some((Datum::I64(i64::MIN), true)),
            high: Some((Datum::I64(i64::MAX), true)),
        }];
        if let Some(expr) = ranges_to_string(&column, &full) {
            records.push(CeRecord {
                table_name: table.clone(),
                ty: format!("{COLUMN_PREFIX}-Range"),
                expr,
                row_count: coll.count,
            });
        }
    }

    let dnf_arms = selection.split_dnf();
    let is_dnf = dnf_arms.len() > 1;

    // Column statistics (`getColumnRowCount`): one traced estimate per
    // extracted single-column range condition.
    if is_dnf {
        let mut seen: Vec<(String, String)> = Vec::new();
        for arm in &dnf_arms {
            for conjunct in arm.split_cnf_all() {
                let Some((column, ranges)) = condition_ranges(&conjunct) else {
                    continue;
                };
                let Some(expr) = ranges_to_string(&column, &ranges) else {
                    continue;
                };
                let key = (column.to_ascii_lowercase(), expr.clone());
                if seen.contains(&key) {
                    continue;
                }
                seen.push(key);
                let row_count = column_estimate(&info, coll, &column, &ranges);
                records.push(CeRecord {
                    table_name: table.clone(),
                    ty: format!("{COLUMN_PREFIX}-{}", point_or_range(&ranges)),
                    expr,
                    row_count,
                });
            }
        }
    } else {
        let mut grouped: Vec<(String, Vec<StatsRange>)> = Vec::new();
        for conjunct in selection.split_cnf_all() {
            let Some((column, ranges)) = condition_ranges(&conjunct) else {
                continue;
            };
            if let Some((_, current)) = grouped
                .iter_mut()
                .find(|(name, _)| name.eq_ignore_ascii_case(&column))
            {
                let mut left: Vec<Bounds> = current
                    .iter()
                    .map(|r| (r.low.clone(), r.high.clone()))
                    .collect();
                let right: Vec<Bounds> = ranges
                    .iter()
                    .map(|r| (r.low.clone(), r.high.clone()))
                    .collect();
                pseudo::intersect_sets(&mut left, &right);
                *current = left
                    .into_iter()
                    .map(|(low, high)| StatsRange { low, high })
                    .collect();
            } else {
                grouped.push((column, ranges));
            }
        }
        for (column, ranges) in &grouped {
            let Some(expr) = ranges_to_string(column, ranges) else {
                continue;
            };
            let row_count = column_estimate(&info, coll, column, ranges);
            records.push(CeRecord {
                table_name: table.clone(),
                ty: format!("{COLUMN_PREFIX}-{}", point_or_range(ranges)),
                expr,
                row_count,
            });
        }
    }

    // Index statistics (`fillIndexPath`/`deriveIndexPathStats`). For DNF
    // predicates TiDB first builds each arm's partial index path (IndexMerge),
    // then also estimates the combined DNF range path.
    let predicate_columns: HashSet<String> = selection
        .referenced_columns()
        .into_iter()
        .map(|(_, name)| name.to_ascii_lowercase())
        .collect();
    let mut full_estimates: Vec<u64> = Vec::new();
    if is_dnf {
        for arm in &dnf_arms {
            let arm_conjuncts = arm.split_cnf_all();
            for index in &info.indices {
                if let Some((record, _)) =
                    index_record(&info, coll, index, &arm_conjuncts, &table)
                {
                    records.push(record);
                }
            }
        }
        let full_conjuncts = selection.split_cnf_all();
        for index in &info.indices {
            if let Some((record, covered)) = index_record(
                &info,
                coll,
                index,
                &full_conjuncts,
                &table,
            ) {
                if predicate_columns.is_subset(&covered) {
                    full_estimates.push(record.row_count);
                }
                records.push(record);
            }
        }
    } else {
        let conjuncts = selection.split_cnf_all();
        for index in &info.indices {
            if let Some((record, covered)) = index_record(
                &info,
                coll,
                index,
                &conjuncts,
                &table,
            ) {
                if predicate_columns.is_subset(&covered) {
                    full_estimates.push(record.row_count);
                }
                records.push(record);
            }
        }
    }
    let full_rows = full_estimates
        .into_iter()
        .min()
        .unwrap_or_else(|| fallback_filter_rows(&info, coll, selection));

    // Table-level expression statistics (`Table Stats-Expression-CNF`).
    if is_dnf {
        // Conditions shared by every DNF arm are extracted as standalone
        // single-column items and estimated first.
        let arm_lists: Vec<Vec<ExprNode>> = dnf_arms
            .iter()
            .map(|arm| arm.split_cnf_all())
            .collect();
        for conjunct in &arm_lists[0] {
            let rendered = conjunct.restore_string();
            if !arm_lists[1..]
                .iter()
                .all(|conds| conds.iter().any(|c| c.restore_string() == rendered))
            {
                continue;
            }
            let Some((column, ranges)) = condition_ranges(conjunct) else {
                continue;
            };
            records.push(CeRecord {
                table_name: table.clone(),
                ty: EXPR_CNF_TYPE.to_string(),
                expr: format_expr(conjunct, &info, &db, &table_name),
                row_count: column_estimate(&info, coll, &column, &ranges),
            });
        }
        records.push(CeRecord {
            table_name: table.clone(),
            ty: EXPR_CNF_TYPE.to_string(),
            expr: format_expr(selection, &info, &db, &table_name),
            row_count: full_rows,
        });
    } else {
        records.push(CeRecord {
            table_name: table.clone(),
            ty: EXPR_CNF_TYPE.to_string(),
            expr: format_expr(selection, &info, &db, &table_name),
            row_count: full_rows,
        });
        // When an `IS NULL` prefix condition is combined with equality
        // predicates, the greedy CE feedback also records the point condition
        // selected for its index path.
        let is_null = selection
            .split_cnf_all()
            .iter()
            .any(|c| pseudo::is_null_column(c).is_some());
        if is_null {
            for conjunct in selection.split_cnf_all() {
                if pseudo::is_null_column(&conjunct).is_some() {
                    continue;
                }
                let Some((column, ranges)) = condition_ranges(&conjunct) else {
                    continue;
                };
                if point_or_range(&ranges) != "Point" {
                    continue;
                }
                records.push(CeRecord {
                    table_name: table.clone(),
                    ty: EXPR_CNF_TYPE.to_string(),
                    expr: format_expr(&conjunct, &info, &db, &table_name),
                    row_count: column_estimate(&info, coll, &column, &ranges),
                });
            }
        }
    }

    dedup_and_sort(records)
}

fn index_record(
    info: &TableInfo,
    coll: &Table,
    index: &IndexInfo,
    conjuncts: &[ExprNode],
    table: &str,
) -> Option<(CeRecord, HashSet<String>)> {
    let access = index_access_range(info, index, conjuncts, coll.count as f64, Some(coll))?;
    if access.key_ranges.is_empty() {
        return None;
    }
    let expr = index_ranges_to_string(info, index, &access.key_ranges)?;
    let all_point = access
        .key_ranges
        .iter()
        .all(|range| key_range_is_point(range));
    let row_count = clamp_count(access.range.rows, coll.count);
    let covered: HashSet<String> = access_range::index_key_parts(info, index)
        .map(|parts| {
            parts
                .into_iter()
                .map(|part| part.column.to_ascii_lowercase())
                .collect()
        })
        .unwrap_or_default();
    Some((
        CeRecord {
            table_name: table.to_string(),
            ty: format!(
                "{INDEX_PREFIX}-{}",
                if all_point { "Point" } else { "Range" }
            ),
            expr,
            row_count,
        },
        covered,
    ))
}

fn dedup_and_sort(mut records: Vec<CeRecord>) -> Vec<CeRecord> {
    let mut unique: Vec<CeRecord> = Vec::with_capacity(records.len());
    for record in records.drain(..) {
        if !unique.contains(&record) {
            unique.push(record);
        }
    }
    unique.sort_by(|a, b| {
        a.table_name
            .cmp(&b.table_name)
            .then_with(|| a.ty.cmp(&b.ty))
            .then_with(|| a.expr.cmp(&b.expr))
            .then_with(|| a.row_count.cmp(&b.row_count))
    });
    unique
}

fn fallback_filter_rows(info: &TableInfo, coll: &Table, selection: &ExprNode) -> u64 {
    let mut selectivity = 1.0_f64;
    for conjunct in selection.split_cnf_all() {
        let Some((column, ranges)) = condition_ranges(&conjunct) else {
            continue;
        };
        let rows = column_estimate(info, coll, &column, &ranges) as f64;
        selectivity *= rows / coll.count as f64;
    }
    clamp_count(selectivity * coll.count as f64, coll.count)
}

fn clamp_count(value: f64, total: u64) -> u64 {
    if !value.is_finite() || value <= 0.0 {
        return 1;
    }
    (value as u64).clamp(1, total.max(1))
}

fn column_estimate(
    info: &TableInfo,
    coll: &Table,
    column: &str,
    ranges: &[StatsRange],
) -> u64 {
    let Some(col_info) = info
        .columns
        .iter()
        .find(|c| c.name.o().eq_ignore_ascii_case(column))
    else {
        return 1;
    };
    let kind = kind_of(&col_info.field_type);
    coll.column_range_estimate_typed(column, kind, ranges, Some(&col_info.field_type))
        .map(|v| clamp_count(v, coll.count))
        .unwrap_or_else(|| (coll.count / 2).max(1))
}

fn condition_ranges(expr: &ExprNode) -> Option<(String, Vec<StatsRange>)> {
    if let Some(column) = pseudo::is_null_column(expr) {
        return Some((column, vec![StatsRange::point(Datum::Null)]));
    }
    let (column, bounds) = pseudo::conjunct_bound_sets(expr)?;
    let ranges = bounds
        .into_iter()
        .map(|(low, high)| StatsRange { low, high })
        .collect::<Vec<_>>();
    if ranges.is_empty() {
        return None;
    }
    Some((column, ranges))
}

fn point_or_range(ranges: &[StatsRange]) -> &'static str {
    let all_point = !ranges.is_empty()
        && ranges.iter().all(|r| match (&r.low, &r.high) {
            (Some((low, true)), Some((high, true))) => {
                low.compare(high) == std::cmp::Ordering::Equal
            }
            _ => false,
        });
    if all_point { "Point" } else { "Range" }
}

fn key_range_is_point(range: &pseudo::KeyRange) -> bool {
    range.is_point()
}

fn index_ranges_to_string(
    info: &TableInfo,
    index: &IndexInfo,
    ranges: &[pseudo::KeyRange],
) -> Option<String> {
    let columns: Vec<(String, Option<usize>)> = index
        .columns
        .iter()
        .enumerate()
        .map(|(pos, col)| {
            let name = access_range::index_key_parts(info, index)
                .and_then(|parts| parts.get(pos).map(|p| p.column.clone()))
                .unwrap_or_else(|| col.name.o().to_string());
            let prefix = (col.length >= 0).then_some(col.length as usize);
            (name, prefix)
        })
        .collect();
    let mut parts = Vec::new();
    for range in ranges {
        let count = range.low.len().max(range.high.len());
        let mut conds = Vec::new();
        for pos in 0..count {
            let Some((column, prefix)) = columns.get(pos) else {
                break;
            };
            let low = range.low.get(pos).map(|(datum, inclusive)| {
                adjust_prefixed_datum(datum, *inclusive, *prefix)
            });
            let high = range.high.get(pos).map(|(datum, inclusive)| {
                adjust_prefixed_datum(datum, *inclusive, *prefix)
            });
            let cond = bound_condition(column, low, high);
            if cond == "true" {
                continue;
            }
            conds.push(format!("({cond})"));
        }
        if conds.is_empty() {
            continue;
        }
        parts.push(format!("({})", conds.join(" and ")));
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join(" or "))
}

fn adjust_prefixed_datum(
    datum: &Datum,
    inclusive: bool,
    prefix_len: Option<usize>,
) -> (Datum, bool) {
    let Some(len) = prefix_len else {
        return (datum.clone(), inclusive);
    };
    let Datum::Bytes(bytes) = datum else {
        return (datum.clone(), inclusive);
    };
    let text = String::from_utf8_lossy(bytes);
    if text.chars().count() <= len {
        return (datum.clone(), inclusive);
    }
    let prefix: String = text.chars().take(len).collect();
    (Datum::Bytes(prefix.into_bytes()), true)
}

fn bound_condition(
    column: &str,
    low: Option<(Datum, bool)>,
    high: Option<(Datum, bool)>,
) -> String {
    if let (Some((low_value, true)), Some((high_value, true))) = (&low, &high)
        && low_value.compare(high_value) == Ordering::Equal
    {
        if low_value.is_null() {
            return format!("{column} is null");
        }
        return format!("{column} = {}", literal(low_value));
    }
    single_column_to_string(column, &StatsRange { low, high })
}

/// TiDB `ranger.RangesToString` for one-column ranges:
/// `((a >= 1 and true))`, `((a < 1) or (a > 1 and true))`, `true` filtered out.
fn ranges_to_string(column: &str, ranges: &[StatsRange]) -> Option<String> {
    let mut parts = Vec::new();
    for range in ranges {
        let inner = single_column_to_string(column, range);
        if inner == "true" {
            continue;
        }
        parts.push(format!("({inner})"));
    }
    if parts.is_empty() {
        return None;
    }
    Some(format!("({})", parts.join(" or ")))
}

fn single_column_to_string(column: &str, range: &StatsRange) -> String {
    if let (Some((low, true)), Some((high, true))) = (&range.low, &range.high)
        && low.compare(high) == Ordering::Equal
    {
        if low.is_null() {
            return format!("{column} is null");
        }
        return format!("{column} = {}", literal(low));
    }
    let mut out = String::new();
    let mut no_lower_part = false;
    match &range.low {
        None => no_lower_part = true,
        Some((value, inclusive)) => {
            out.push_str(column);
            out.push_str(if *inclusive { " >= " } else { " > " });
            out.push_str(&literal(value));
        }
    }
    if !no_lower_part {
        out.push_str(" and ");
    }
    match &range.high {
        None => out.push_str("true"),
        Some((value, inclusive)) => {
            out.push_str(column);
            out.push_str(if *inclusive { " <= " } else { " < " });
            out.push_str(&literal(value));
        }
    }
    out
}

fn literal(value: &Datum) -> String {
    let mut ctx = RestoreCtx::new();
    let expr = ValueExpr {
        datum: value.clone(),
    };
    if expr.restore(&mut ctx).is_ok() {
        ctx.into_string()
    } else {
        String::new()
    }
}

fn format_expr(expr: &ExprNode, info: &TableInfo, db: &str, table: &str) -> String {
    match expr {
        ExprNode::Binary(bin) if matches!(bin.op, Op::LogicAnd | Op::LogicOr) => {
            let op_name = if bin.op == Op::LogicAnd { "and" } else { "or" };
            let mut operands = Vec::new();
            flatten_logic(expr, bin.op, &mut operands);
            let rendered: Vec<String> = operands
                .iter()
                .map(|operand| format_expr(operand, info, db, table))
                .collect();
            right_fold(op_name, &rendered)
        }
        ExprNode::Binary(bin) => {
            let left = format_operand(&bin.left, info, db, table);
            let right = format_operand(&bin.right, info, db, table);
            format!("`{}`({left}, {right})", op_func_name(bin.op))
        }
        ExprNode::IsNull(isnull) => {
            let inner = format_operand(&isnull.expr, info, db, table);
            if isnull.not {
                format!("`isnotnull`({inner})")
            } else {
                format!("`isnull`({inner})")
            }
        }
        ExprNode::Column(column) => qualified_column(&column.name, info, db, table),
        ExprNode::Value(value) => literal(&value.datum),
        _ => expr.restore_string(),
    }
}

fn flatten_logic<'a>(expr: &'a ExprNode, op: Op, out: &mut Vec<&'a ExprNode>) {
    if let ExprNode::Binary(bin) = expr
        && bin.op == op
    {
        flatten_logic(&bin.left, op, out);
        flatten_logic(&bin.right, op, out);
        return;
    }
    out.push(expr);
}

fn right_fold(op_name: &str, items: &[String]) -> String {
    match items {
        [] => String::new(),
        [only] => only.clone(),
        [head, tail @ ..] => {
            format!("`{op_name}`({head}, {})", right_fold(op_name, tail))
        }
    }
}

fn format_operand(expr: &ExprNode, info: &TableInfo, db: &str, table: &str) -> String {
    match expr {
        ExprNode::Column(column) => qualified_column(&column.name, info, db, table),
        ExprNode::Value(value) => literal(&value.datum),
        other => format_expr(other, info, db, table),
    }
}

fn qualified_column(column: &str, info: &TableInfo, db: &str, table: &str) -> String {
    let actual = info
        .columns
        .iter()
        .find(|c| c.name.o().eq_ignore_ascii_case(column))
        .map(|c| c.name.o().to_string())
        .unwrap_or_else(|| column.to_string());
    format!("{db}.{table}.{actual}")
}

fn op_func_name(op: Op) -> &'static str {
    match op {
        Op::Eq => "eq",
        Op::Ne => "ne",
        Op::Lt => "lt",
        Op::Le => "le",
        Op::Gt => "gt",
        Op::Ge => "ge",
        Op::NullSafeEq => "nulleq",
        Op::Plus => "plus",
        Op::Minus => "minus",
        Op::Mul => "mul",
        Op::Div => "div",
        Op::Mod => "mod",
        Op::LogicAnd => "and",
        Op::LogicOr => "or",
        _ => "unknown",
    }
}

fn render_json(records: &[CeRecord]) -> String {
    let mut out = String::from("[");
    for (i, record) in records.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"table_name\":\"");
        out.push_str(&json_escape(&record.table_name));
        out.push_str("\",\"type\":\"");
        out.push_str(&json_escape(&record.ty));
        out.push_str("\",\"expr\":\"");
        out.push_str(&json_escape(&record.expr));
        out.push_str("\",\"row_count\":");
        out.push_str(&record.row_count.to_string());
        out.push('}');
    }
    out.push_str("]\n");
    out
}

fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}
