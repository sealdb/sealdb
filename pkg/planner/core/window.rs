//! Window plan shaping (TiDB `optimizeByShuffle4Window` / physical window).
//! Prefer IndexReader when the window order is an index prefix; skip Shuffle
//! when `tidb_window_concurrency <= 1` or no Sort is required.

use super::physical_plans::{ExplainMeta, PhysicalPlan};
use sealdb_expression::window_concurrency;
use sealdb_infoschema::InfoSchema;
use sealdb_parser::ast::SelectStmt;
use sealdb_parser::ast::expressions::{
    ExprNode, WindowFrameBound, WindowFrameUnits, WindowFuncExpr,
};
use sealdb_parser::opcode::Op;
use sealdb_statistics::Handle;
use sealdb_types::Datum;

/// `*` / `t.*` select item in either AST spelling (parser text or lowered
/// wildcard value).
fn is_star_expr(expr: &ExprNode) -> bool {
    match expr {
        ExprNode::Column(col) => col.name == "*",
        ExprNode::Value(value) => {
            matches!(&value.datum, Datum::Bytes(bytes) if bytes == b"*")
        }
        _ => false,
    }
}

/// Build Projection → [Shuffle →] Window → [Sort →] [ShuffleReceiver →] child.
pub fn build_window_plan(
    child: PhysicalPlan,
    select: &SelectStmt,
    is: Option<&InfoSchema>,
    current_db: &str,
    stats: Option<&Handle>,
) -> PhysicalPlan {
    let table = select.from.as_ref().map(|t| t.name.as_str()).unwrap_or("t");
    let schema = if current_db.is_empty() {
        "select".to_string()
    } else {
        current_db.to_string()
    };
    let mut win_col = window_result_column_id(select, is, current_db);
    // The window function may not be the first field (`select b, row_number()…`).
    let (win, outer) = select
        .fields
        .iter()
        .map(|f| extract_window_outer(&f.expr))
        .find(|(w, _)| w.is_some())
        .unwrap_or((None, None));
    // Multiple window functions stack: TiDB plans the last select item first
    // and keeps a `Shuffle` between consecutive windows.
    let window_funcs: Vec<&WindowFuncExpr> = select
        .fields
        .iter()
        .filter_map(|field| match &field.expr {
            ExprNode::Window(window) => Some(window),
            _ => None,
        })
        .collect();
    if window_funcs.len() > 1 {
        return build_multi_window_plan(
            child,
            select,
            is,
            current_db,
            stats,
            &window_funcs,
            win_col,
            &schema,
            table,
        );
    }

    let mut plan_shape = window_shape(win, &schema, table, win_col);
    // A `PARTITION BY` expression is materialised in a projection below the
    // window and referenced by its plan column (`partition by a+1` →
    // `partition by Column#5`).
    let expr_parts: Vec<&ExprNode> = win
        .map(|win| {
            win.spec
                .partition_by
                .iter()
                .filter(|expr| !matches!(expr, ExprNode::Column(_)))
                .collect()
        })
        .unwrap_or_default();
    let mut expr_projection: Option<Vec<String>> = None;
    if !expr_parts.is_empty() {
        let base = win_col;
        let qual = |c: &str| format!("{schema}.{table}.{c}");
        let mut items = Vec::new();
        let mut labels = Vec::new();
        for (idx, expr) in expr_parts.iter().enumerate() {
            let id = base + idx;
            items.push(format!(
                "{}->Column#{id}",
                super::explain::explain_pushed_filter(table, expr)
            ));
            labels.push(format!("Column#{id}"));
        }
        win_col = base + expr_parts.len();
        let order = plan_shape.order_qual.clone();
        let desc = plan_shape.order_desc.clone();
        plan_shape.part_qual = labels.clone();
        plan_shape.window_info =
            make_window_info(win.unwrap(), win_col, &labels, &order, &desc, &qual);
        let mut keys = labels;
        for key in &order {
            if !keys.iter().any(|k| k == key) {
                keys.push(key.clone());
            }
        }
        plan_shape.sort_by = keys.join(", ");
        expr_projection = Some(items);
    }
    let partition_ndv = partition_ndv(win, select, current_db, stats);
    // TiDB scales shuffle concurrency by partition NDV; skip when NDV ≤ 1.
    let concurrency = window_concurrency().min(partition_ndv.max(1));

    // Access path: an index that is ordered by the window keys removes the
    // Sort (`keep order:true`); otherwise a covering index still beats a table
    // scan. With neither, keep the table scan.
    let keys: Vec<String> = plan_shape
        .part_qual
        .iter()
        .chain(plan_shape.order_qual.iter())
        .cloned()
        .collect();
    let (mut child, index_ordered) = maybe_index_for_window(child, select, is, current_db, &keys);
    if index_ordered
        && let PhysicalPlan::IndexReader {
            pushed,
            explain_meta,
            ..
        } = &mut child
        && pushed.is_none()
        && explain_meta.keep_order.is_none()
    {
        // The window's `Sort` is elided because the index delivers the keys:
        // mark the scan keep-order for EXPLAIN (`IndexFullScan keep order:true`).
        explain_meta.keep_order = Some(super::physical_plans::KeepOrderMeta::default());
    }
    if let Some(items) = expr_projection {
        child = PhysicalPlan::Projection {
            explain_meta: ExplainMeta {
                projection_est: None,
                ..Default::default()
            },
            exprs: items,
            child: Box::new(child),
        };
    }

    let needs_sort = !keys.is_empty() && !index_ordered;
    // TiDB `DeriveTopNFromWindow`: `… WHERE rn <= N` above a `row_number()`
    // window bounds how many rows the window can ever need, so a `TopN`
    // (`Limit` without an ORDER BY) goes below it. The window's child must be
    // the data source itself (no aggregate / join / projection below).
    let planted = partition_is_clustered_prefix(win, select, is, current_db);
    // TiDB `optimizeByShuffle4Window`: only windows partitioned by a column can
    // shuffle, and an index-ordered child already ships each partition to one
    // worker. An unpartitioned window has nothing to shuffle at all. A
    // clustered-index prefix already arrives grouped by partition (the range
    // scan walks the handle in order), so `optimizeByShuffle4Window` skips the
    // shuffle and keeps the per-partition `Sort`/`TopN`.
    let use_shuffle = concurrency > 1
        && partition_ndv > 1
        && !plan_shape.part_qual.is_empty()
        && !index_ordered
        && !planted;

    let derived = derived_window_limit(
        select,
        win,
        win_col,
        &plan_shape,
        matches!(
            child,
            PhysicalPlan::TableReader { .. } | PhysicalPlan::IndexReader { .. }
        ),
        planted,
        select
            .selection
            .as_ref()
            .filter(|_| outer.is_none())
            .and_then(|selection| window_row_bound(selection, win_col)),
    );

    if let Some(count) = derived {
        if planted {
            // A partitioned `TopN` must stay per-partition: it cannot order the
            // whole input, so the window's own `Sort` remains above the cop
            // `TopN` (TiDB `PhysicalWindow` keeps it).
            child = PhysicalPlan::TopN {
                child: Box::new(child),
                explain_meta: ExplainMeta {
                    info: Some(format!(
                        "partition by {} order by {}",
                        plan_shape.part_qual.join(", "),
                        plan_shape.topn_by_info
                    )),
                    ..Default::default()
                },
                offset: 0,
                count,
            };
            child = PhysicalPlan::Sort {
                explain_meta: ExplainMeta {
                    info: Some(plan_shape.sort_by.clone()),
                    ..Default::default()
                },
                child: Box::new(child),
            };
        } else if plan_shape.has_order && count > 1 {
            child = PhysicalPlan::TopN {
                child: Box::new(child),
                explain_meta: ExplainMeta {
                    info: Some(plan_shape.topn_by_info.clone()),
                    ..Default::default()
                },
                offset: 0,
                count,
            };
        } else {
            child = super::planbuilder::push_limit_into_cop(PhysicalPlan::limit(child, 0, count));
        }
    } else if needs_sort {
        if use_shuffle {
            child = PhysicalPlan::ShuffleReceiver {
                child: Box::new(child),
            };
        }
        child = PhysicalPlan::Sort {
            explain_meta: ExplainMeta {
                info: Some(plan_shape.sort_by.clone()),
                ..Default::default()
            },
            child: Box::new(child),
        };
    }

    let window = PhysicalPlan::Window {
        explain_meta: super::physical_plans::ExplainMeta {
            info: Some(plan_shape.window_info),
            ..Default::default()
        },
        child: Box::new(child),
    };

    let body = if needs_sort && use_shuffle {
        PhysicalPlan::Shuffle {
            explain_meta: super::physical_plans::ExplainMeta {
                info: Some(format!(
                    "execution info: concurrency:{concurrency}, data sources:[{}]",
                    shuffle_data_source(&window)
                )),
                ..Default::default()
            },
            child: Box::new(window),
        }
    } else {
        window
    };
    // TiDB plans the query-level ORDER BY / LIMIT above the Window operator; the
    // window's own Sort only establishes partition / peer order below it. Without
    // this, `... OVER (PARTITION BY name ORDER BY id) ... ORDER BY id` returned
    // rows in window order (4 before 3).
    let body = apply_window_outer_order(body, select, win, is, &schema, table, current_db, stats);

    // A derived table is inlined by TiDB before the window plan is built, so
    // its seed ends at the window itself: the outer query's projection (or the
    // derived-table alias) names the window column directly.
    if super::planbuilder::in_derived_seed() {
        return body;
    }

    let proj = match outer {
        Some((Op::Minus, rhs)) => {
            let rhs = match rhs {
                ExprNode::Column(c) => {
                    let tbl = c.table.as_deref().unwrap_or(table);
                    format!("{schema}.{tbl}.{}", c.name)
                }
                other => other.restore_string(),
            };
            // TiDB allocates an extra id for the arithmetic result.
            format!("minus(Column#{win_col}, {rhs})->Column#{}", win_col + 2)
        }
        Some((Op::Plus, rhs)) => {
            let rhs = match rhs {
                ExprNode::Column(c) => {
                    let tbl = c.table.as_deref().unwrap_or(table);
                    format!("{schema}.{tbl}.{}", c.name)
                }
                other => other.restore_string(),
            };
            format!("plus(Column#{win_col}, {rhs})->Column#{}", win_col + 2)
        }
        _ => format!("Column#{win_col}->Column#{}", win_col + 1),
    };
    PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: None,
            ..Default::default()
        },
        exprs: vec![proj],
        child: Box::new(body),
    }
}

/// Stack several window functions: TiDB plans the last select item first and
/// inserts a `Shuffle` above each inner window before the next one, so the
/// first item's window ends up outermost.
#[allow(clippy::too_many_arguments)]
fn build_multi_window_plan(
    child: PhysicalPlan,
    select: &SelectStmt,
    is: Option<&InfoSchema>,
    current_db: &str,
    stats: Option<&Handle>,
    windows: &[&WindowFuncExpr],
    base: usize,
    schema: &str,
    table: &str,
) -> PhysicalPlan {
    let concurrency = window_concurrency();
    let qual = |c: &str| format!("{schema}.{table}.{c}");
    let mut keys: Vec<String> = Vec::new();
    for win in windows {
        for expr in win
            .spec
            .partition_by
            .iter()
            .chain(win.spec.order_by.iter().map(|item| &item.expr))
        {
            if let ExprNode::Column(col) = expr {
                let label = qual(&col.name);
                if !keys.iter().any(|key| key == &label) {
                    keys.push(label);
                }
            }
        }
    }
    let (child, _) = maybe_index_for_window(child, select, is, current_db, &keys);
    let n = windows.len();
    let mut plan = child;
    for (idx, win) in windows.iter().enumerate().rev() {
        let id = base + n - idx;
        let shape = window_shape(Some(win), schema, table, id);
        if idx + 1 == n {
            let keys: Vec<String> = shape
                .part_qual
                .iter()
                .chain(shape.order_qual.iter())
                .cloned()
                .collect();
            if !keys.is_empty() {
                plan = PhysicalPlan::ShuffleReceiver {
                    child: Box::new(plan),
                };
                plan = PhysicalPlan::Sort {
                    explain_meta: ExplainMeta {
                        info: Some(shape.sort_by.clone()),
                        ..Default::default()
                    },
                    child: Box::new(plan),
                };
            }
        } else {
            plan = PhysicalPlan::Shuffle {
                explain_meta: super::physical_plans::ExplainMeta {
                    info: Some(format!(
                        "execution info: concurrency:{concurrency}, data sources:[{}]",
                        shuffle_data_source(&plan)
                    )),
                    ..Default::default()
                },
                child: Box::new(plan),
            };
        }
        plan = PhysicalPlan::Window {
            explain_meta: super::physical_plans::ExplainMeta {
                info: Some(shape.window_info),
                ..Default::default()
            },
            child: Box::new(plan),
        };
    }
    plan = apply_window_outer_order(
        plan,
        select,
        windows.first().copied(),
        is,
        schema,
        table,
        current_db,
        stats,
    );
    if super::planbuilder::in_derived_seed() {
        return plan;
    }
    let outer_id = base + n;
    PhysicalPlan::Projection {
        explain_meta: ExplainMeta {
            projection_est: None,
            ..Default::default()
        },
        exprs: vec![format!("Column#{outer_id}->Column#{}", outer_id + 1)],
        child: Box::new(plan),
    }
}

/// Data source label TiDB prints in `Shuffle`'s execution info: the node the
/// window's rows actually come from.
fn shuffle_data_source(plan: &PhysicalPlan) -> &'static str {
    match plan {
        PhysicalPlan::Window { child, .. }
        | PhysicalPlan::Sort { child, .. }
        | PhysicalPlan::ShuffleReceiver { child }
        | PhysicalPlan::Limit { child, .. }
        | PhysicalPlan::TopN { child, .. } => shuffle_data_source(child),
        PhysicalPlan::Projection { .. } => "Projection",
        PhysicalPlan::IndexReader { .. }
        | PhysicalPlan::IndexLookUpReader { .. }
        | PhysicalPlan::IndexMerge { .. } => "IndexReader",
        _ => "TableReader",
    }
}

struct WindowShape {
    window_info: String,
    sort_by: String,
    /// Qualified `partition by` keys, in index order.
    part_qual: Vec<String>,
    /// Qualified `order by` keys, in index order.
    order_qual: Vec<String>,
    /// `order by` direction of each `order_qual` key.
    order_desc: Vec<bool>,
    /// `by_info` for a derived `TopN` (`label[:desc], …`).
    topn_by_info: String,
    has_order: bool,
}

fn window_shape(
    win: Option<&WindowFuncExpr>,
    schema: &str,
    table: &str,
    win_col: usize,
) -> WindowShape {
    let Some(win) = win else {
        return WindowShape {
            window_info: format!("row_number()->Column#{win_col}"),
            sort_by: String::new(),
            part_qual: Vec::new(),
            order_qual: Vec::new(),
            order_desc: Vec::new(),
            topn_by_info: String::new(),
            has_order: false,
        };
    };
    let qual = |c: &str| format!("{schema}.{table}.{c}");
    let part_cols: Vec<&str> = win
        .spec
        .partition_by
        .iter()
        .filter_map(|e| match e {
            ExprNode::Column(c) => Some(c.name.as_str()),
            _ => None,
        })
        .collect();
    let order_cols: Vec<&str> = win
        .spec
        .order_by
        .iter()
        .filter_map(|item| match &item.expr {
            ExprNode::Column(c) => Some(c.name.as_str()),
            _ => None,
        })
        .collect();
    let order_desc: Vec<bool> = win.spec.order_by.iter().map(|item| item.desc).collect();

    let part_qual: Vec<String> = part_cols.iter().map(|c| qual(c)).collect();
    let order_qual: Vec<String> = order_cols.iter().map(|c| qual(c)).collect();

    let mut sort_keys = part_qual.clone();
    for c in &order_qual {
        if !sort_keys.iter().any(|k| k == c) {
            sort_keys.push(c.clone());
        }
    }

    let window_info = make_window_info(win, win_col, &part_qual, &order_qual, &order_desc, &qual);

    // `by_info` for a derived `TopN`: the window's own ORDER BY, descriptors
    // included (`t.a:desc`).
    let topn_by_info = win
        .spec
        .order_by
        .iter()
        .filter_map(|item| match &item.expr {
            ExprNode::Column(c) => {
                let label = qual(&c.name);
                Some(if item.desc {
                    format!("{label}:desc")
                } else {
                    label
                })
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(", ");

    WindowShape {
        window_info,
        sort_by: sort_keys.join(", "),
        part_qual,
        order_qual,
        order_desc,
        topn_by_info,
        has_order: !win.spec.order_by.is_empty(),
    }
}

/// Apply the query-level `ORDER BY` / `LIMIT` on top of the Window plan.
/// The window's own `Sort` uses `partition by … order by …` keys, so a query
/// `ORDER BY` that is a prefix of those keys is already satisfied and gets no
/// extra `Sort` (TiDB `PhysicalWindow` keeps the child order).
#[allow(clippy::too_many_arguments)]
fn apply_window_outer_order(
    mut plan: PhysicalPlan,
    select: &SelectStmt,
    win: Option<&WindowFuncExpr>,
    is: Option<&InfoSchema>,
    schema: &str,
    table: &str,
    current_db: &str,
    stats: Option<&Handle>,
) -> PhysicalPlan {
    let ordered = !select.order_by.is_empty() && !window_order_covers(win, select, schema, table);
    let limit = select.limit;
    let offset = select.offset;
    if ordered {
        let by_info = super::planbuilder::topn_by_info(select, is, current_db);
        let est_rows = select
            .from
            .as_ref()
            .map(|from| super::plan_cost::table_row_count(stats, from, current_db))
            .unwrap_or(1.0);
        if let Some(lim) = limit
            && offset.unwrap_or(0) == 0
            && super::plan_cost::prefer_topn(est_rows, lim)
        {
            return PhysicalPlan::TopN {
                child: Box::new(plan),
                explain_meta: ExplainMeta {
                    info: Some(by_info),
                    ..Default::default()
                },
                offset: 0,
                count: lim,
            };
        }
        plan = PhysicalPlan::Sort {
            child: Box::new(plan),
            explain_meta: ExplainMeta {
                info: Some(by_info),
                ..Default::default()
            },
        };
    }
    if let Some(lim) = limit {
        plan = PhysicalPlan::limit(plan, offset.unwrap_or(0), lim);
    } else if offset.is_some() {
        plan = PhysicalPlan::limit(plan, offset.unwrap_or(0), u64::MAX);
    }
    plan
}

/// True when the window's `Sort` keys (`partition by` then `order by`) already
/// provide the query-level `ORDER BY` order as a prefix.
fn window_order_covers(
    win: Option<&WindowFuncExpr>,
    select: &SelectStmt,
    schema: &str,
    table: &str,
) -> bool {
    let Some(win) = win else {
        return false;
    };
    let mut keys: Vec<String> = Vec::new();
    for expr in win
        .spec
        .partition_by
        .iter()
        .chain(win.spec.order_by.iter().map(|item| &item.expr))
    {
        let ExprNode::Column(c) = expr else {
            return false;
        };
        let label = format!("{schema}.{table}.{}", c.name);
        if !keys.iter().any(|k| k == &label) {
            keys.push(label);
        }
    }
    if keys.is_empty() {
        return false;
    }
    for (idx, item) in select.order_by.iter().enumerate() {
        if item.desc {
            return false;
        }
        let ExprNode::Column(c) = &item.expr else {
            return false;
        };
        let label = format!("{schema}.{table}.{}", c.name);
        if keys.get(idx) != Some(&label) {
            return false;
        }
    }
    true
}

fn format_over(
    part: &[String],
    order: &[String],
    order_desc: &[bool],
    win: &WindowFuncExpr,
) -> String {
    let mut s = String::from("over(");
    let mut first = true;
    if !part.is_empty() {
        s.push_str("partition by ");
        s.push_str(&part.join(", "));
        first = false;
    }
    if !order.is_empty() {
        if !first {
            s.push(' ');
        }
        s.push_str("order by ");
        let keys = order
            .iter()
            .enumerate()
            .map(|(i, key)| {
                if order_desc.get(i).copied().unwrap_or(false) {
                    format!("{key} desc")
                } else {
                    key.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        s.push_str(&keys);
        first = false;
    }
    if win.name.eq_ignore_ascii_case("row_number") {
        // TiDB ignores an explicit frame for a ranking function: `row_number()`
        // always reads the current row only, so the plan prints the default.
        if !first {
            s.push(' ');
        }
        s.push_str("rows between current row and current row");
    } else if let Some(frame) = &win.spec.frame {
        if !first {
            s.push(' ');
        }
        let unit = match frame.units {
            WindowFrameUnits::Rows => "rows",
            WindowFrameUnits::Range => "range",
            WindowFrameUnits::Groups => "groups",
        };
        s.push_str(unit);
        s.push_str(" between ");
        s.push_str(&bound_str(&frame.start));
        s.push_str(" and ");
        s.push_str(&bound_str(&frame.end));
    } else if !order.is_empty() {
        if !first {
            s.push(' ');
        }
        s.push_str("range between unbounded preceding and current row");
    }
    s.push(')');
    s
}

fn make_window_info<F: Fn(&str) -> String>(
    win: &WindowFuncExpr,
    win_col: usize,
    part: &[String],
    order: &[String],
    order_desc: &[bool],
    qual: &F,
) -> String {
    let over = format_over(part, order, order_desc, win);
    let fname = win.name.to_ascii_lowercase();
    if fname == "row_number" && win.args.is_empty() {
        return format!("row_number()->Column#{win_col} {over}");
    }
    let arg = win
        .args
        .first()
        .map(|a| match a {
            ExprNode::Column(c) => format!("cast({}, decimal(10,0) BINARY)", qual(&c.name)),
            other => other.restore_string(),
        })
        .unwrap_or_default();
    format!("{fname}({arg})->Column#{win_col} {over}")
}

fn bound_str(b: &WindowFrameBound) -> String {
    match b {
        WindowFrameBound::UnboundedPreceding => "unbounded preceding".into(),
        WindowFrameBound::Preceding(n) => format!("{n} preceding"),
        WindowFrameBound::CurrentRow => "current row".into(),
        WindowFrameBound::Following(n) => format!("{n} following"),
        WindowFrameBound::UnboundedFollowing => "unbounded following".into(),
        WindowFrameBound::IntervalPreceding { value, unit } => {
            format!("interval {value} {unit} preceding")
        }
        WindowFrameBound::IntervalFollowing { value, unit } => {
            format!("interval {value} {unit} following")
        }
    }
}

/// Pick an index for the window's child: an index whose leading columns are
/// the window keys (`partition by` then `order by`) removes the `Sort`; a
/// covering index still beats a table scan. Returns the plan and whether the
/// scan already produces the window order (`keep order:true`).
fn maybe_index_for_window(
    child: PhysicalPlan,
    select: &SelectStmt,
    is: Option<&InfoSchema>,
    current_db: &str,
    keys: &[String],
) -> (PhysicalPlan, bool) {
    let (table, partitions, row_count, pushed, existing_index, has_range_scan) = match &child {
        PhysicalPlan::TableReader {
            table,
            partitions,
            row_count,
            pushed,
            explain_meta,
            ..
        } => (
            table,
            partitions,
            row_count,
            pushed,
            None,
            explain_meta.range_scan.is_some(),
        ),
        PhysicalPlan::IndexReader {
            table,
            partitions,
            row_count,
            pushed,
            index,
            ..
        } => (
            table,
            partitions,
            row_count,
            pushed,
            Some(index.as_str()),
            false,
        ),
        _ => return (child, false),
    };
    let Some(from) = &select.from else {
        return (child, false);
    };
    let Some(is) = is else {
        return (child, false);
    };
    let schema = from
        .schema
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(current_db);
    let Some(info) = is.table_by_name(schema, from.resolve_name()) else {
        return (child, false);
    };
    // A window plan only needs the columns its fields, filter and sort keys
    // reference. Star selects need every column, so they keep the table scan
    // unless an index already provides the window order.
    let mut referenced: Vec<(Option<String>, String)> = Vec::new();
    let mut needs_all = false;
    for field in &select.fields {
        if is_star_expr(&field.expr) {
            needs_all = true;
            continue;
        }
        field.expr.collect_columns(&mut referenced);
    }
    if let Some(selection) = &select.selection {
        selection.collect_columns(&mut referenced);
    }
    let mut needed: Vec<String> = referenced
        .into_iter()
        .map(|(_, name)| name)
        // Derived-table aliases (`rownumber`) are not table columns.
        .filter(|name| {
            info.columns
                .iter()
                .any(|c| c.name.l() == name.to_ascii_lowercase())
        })
        .collect();
    needed.sort();
    needed.dedup();
    let covering = |index: &sealdb_meta::model::IndexInfo| -> bool {
        !needs_all && info.index_covers(index, &needed)
    };
    // The access path may already have picked a covering index (e.g. a
    // predicate on a non-leading key part). Keep it and just report whether it
    // delivers the window keys in order.
    if let Some(current) = existing_index {
        let keeps_order = info
            .indices
            .iter()
            .filter(|index| !index.invisible)
            .any(|index| {
                index.name.o().eq_ignore_ascii_case(current)
                    && covering(index)
                    && index_orders(index, keys)
            });
        return (child, keeps_order);
    }
    // A clustered table scan yields handle order, so when the window keys are
    // a prefix of the clustered handle the table scan already supplies them
    // (no Sort and no covering secondary index needed). A decided key range
    // (`TableRangeScan`) is not treated as an ordered window source by TiDB.
    if handle_orders_window(info, keys) && !has_range_scan {
        let mut ordered_child = child.clone();
        if let PhysicalPlan::TableReader { keep_order, .. } = &mut ordered_child {
            *keep_order = true;
        }
        return (ordered_child, true);
    }
    // PRIMARY first: it leads both the covering and the ordered choice on the
    // clustered-index suites. An ordered index only wins when it also covers
    // every column the window (and its parent) reads, otherwise the read
    // cannot answer the query.
    let mut ordered: Option<&sealdb_meta::model::IndexInfo> = None;
    let mut cover: Option<&sealdb_meta::model::IndexInfo> = None;
    for index in info.indices.iter().filter(|index| !index.invisible) {
        if ordered.is_none() && covering(index) && index_orders(index, keys) {
            ordered = Some(index);
        }
        if cover.is_none() && covering(index) {
            cover = Some(index);
        }
        if ordered.is_some() && cover.is_some() {
            break;
        }
    }
    match ordered.or(cover) {
        Some(index) => {
            let keeps_order = index_orders(index, keys);
            // A real pushed filter stays on the covering read as its cop
            // `Selection` (`index:Selection`); dropping it would return the
            // rows the data source already filtered out.
            let filter = pushed.clone().filter(is_real_filter);
            (
                index_reader(table, partitions, index, *row_count, filter),
                keeps_order,
            )
        }
        None => (child, false),
    }
}

/// Bytes values are EXPLAIN-only markers (`RANGE_SEL|…`, …), never row
/// filters.
fn is_real_filter(expr: &ExprNode) -> bool {
    !matches!(
        expr,
        ExprNode::Value(sealdb_parser::ast::expressions::ValueExpr {
            datum: sealdb_types::Datum::Bytes(_),
            ..
        })
    )
}

/// True when the table's clustered handle leading columns equal the window
/// keys, so a full table scan already emits rows in the required order.
pub(crate) fn select_window_handle_ordered(
    select: &SelectStmt,
    info: &sealdb_meta::model::TableInfo,
) -> bool {
    let Some(window) = select
        .fields
        .iter()
        .map(|f| extract_window_outer(&f.expr))
        .find_map(|(w, _)| w)
    else {
        return false;
    };
    let mut keys: Vec<String> = Vec::new();
    for expr in window
        .spec
        .partition_by
        .iter()
        .chain(window.spec.order_by.iter().map(|item| &item.expr))
    {
        for (_, name) in expr.referenced_columns() {
            let name = name.to_string();
            if !keys.iter().any(|have| have.eq_ignore_ascii_case(&name)) {
                keys.push(name);
            }
        }
    }
    handle_orders_window(info, &keys)
}

fn handle_orders_window(info: &sealdb_meta::model::TableInfo, keys: &[String]) -> bool {
    if keys.is_empty() || !info.pk_is_clustered() {
        return false;
    }
    if !info.common_handle
        && let Some(handle) = info.handle_column()
        && handle.field_type.is_unsigned()
    {
        return false;
    }
    let Some(pk) = info.indices.iter().find(|idx| idx.primary) else {
        return false;
    };
    if keys.len() > pk.columns.len() {
        return false;
    }
    keys.iter().enumerate().all(|(i, key)| {
        let column = key.rsplit('.').next().unwrap_or(key);
        pk.columns[i].name.o().eq_ignore_ascii_case(column)
    })
}

/// True when the index's leading columns are exactly the window keys in order
/// (`keys` are qualified labels; the index stores bare column names).
fn index_orders(index: &sealdb_meta::model::IndexInfo, keys: &[String]) -> bool {
    if keys.is_empty() || keys.len() > index.columns.len() {
        return false;
    }
    keys.iter().enumerate().all(|(i, key)| {
        let column = key.rsplit('.').next().unwrap_or(key);
        index.columns[i].name.o().eq_ignore_ascii_case(column)
    })
}

fn index_reader(
    table: &str,
    partitions: &[i64],
    index: &sealdb_meta::model::IndexInfo,
    row_count: f64,
    pushed: Option<ExprNode>,
) -> PhysicalPlan {
    let index_columns: Vec<String> = index
        .columns
        .iter()
        .map(|c| c.name.o().to_string())
        .collect();
    PhysicalPlan::IndexReader {
        table: table.to_string(),
        index: index.name.o().to_string(),
        partitions: partitions.to_vec(),
        row_count,
        pushed,
        explain_meta: ExplainMeta {
            index_columns,
            partition_access: String::new(),
            partition_names: Vec::new(),
            ..Default::default()
        },
        seek_ranges: None,
    }
}

pub(crate) fn window_result_column_id(
    select: &SelectStmt,
    is: Option<&InfoSchema>,
    current_db: &str,
) -> usize {
    // A window over an inlined CTE allocates its result column after the CTE
    // body and its (rebuilt) output columns.
    if let Some(id) = super::planbuilder::replay_cte_window_column_id(select, is, current_db) {
        return id;
    }
    if let Some(from) = &select.from {
        let schema = from
            .schema
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(current_db);
        if let Some(info) = is.and_then(|is| is.table_by_name(schema, from.resolve_name())) {
            let extra = if info.pk_is_handle || info.common_handle {
                2
            } else {
                3
            };
            return info.columns.len() + extra;
        }
    }
    6
}

/// Plan column id of the first SELECT-list window function's result. With more
/// than one window TiDB plans the last item first, so the first item's window is
/// outermost and takes the highest id (`row_number() over (), rn() over (p)` on
/// a 3-column table → the first is `Column#8`, the second `Column#7`). A
/// `PARTITION BY` expression additionally materialises a projection column
/// below the window, shifting all window ids up.
pub(crate) fn first_window_result_column_id(
    select: &SelectStmt,
    is: Option<&InfoSchema>,
    current_db: &str,
) -> usize {
    let expr_parts: usize = select
        .fields
        .iter()
        .filter_map(|field| match &field.expr {
            ExprNode::Window(window) => Some(
                window
                    .spec
                    .partition_by
                    .iter()
                    .filter(|expr| !matches!(expr, ExprNode::Column(_)))
                    .count(),
            ),
            _ => None,
        })
        .sum();
    let windows = select
        .fields
        .iter()
        .filter(|field| matches!(&field.expr, ExprNode::Window(_)))
        .count();
    let base = window_result_column_id(select, is, current_db) + expr_parts;
    if windows > 1 { base + windows } else { base }
}

/// TiDB `partitionByIsPrefixOfClusteredIndex`: every `PARTITION BY` key is a
/// plain column and names, in order, the leading columns of the clustered
/// PRIMARY KEY. Only then can a per-partition cop `TopN` seek the keys.
fn partition_is_clustered_prefix(
    win: Option<&WindowFuncExpr>,
    select: &SelectStmt,
    is: Option<&InfoSchema>,
    current_db: &str,
) -> bool {
    let Some(win) = win else {
        return false;
    };
    let mut part: Vec<&str> = Vec::new();
    for expr in &win.spec.partition_by {
        let ExprNode::Column(col) = expr else {
            return false;
        };
        part.push(col.name.as_str());
    }
    if part.is_empty() {
        return false;
    }
    let Some(from) = &select.from else {
        return false;
    };
    let Some(is) = is else {
        return false;
    };
    let schema = from
        .schema
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(current_db);
    let Some(info) = is.table_by_name(schema, from.resolve_name()) else {
        return false;
    };
    if !info.pk_is_clustered() {
        return false;
    }
    let Some(pk) = info.indices.iter().find(|idx| idx.primary) else {
        return false;
    };
    if pk.columns.len() < part.len() {
        return false;
    }
    pk.columns
        .iter()
        .zip(part.iter())
        .all(|(key, col)| key.name.o().eq_ignore_ascii_case(col))
}

fn partition_ndv(
    win: Option<&WindowFuncExpr>,
    select: &SelectStmt,
    current_db: &str,
    stats: Option<&Handle>,
) -> u64 {
    let Some(win) = win else {
        return u64::MAX;
    };
    if win.spec.partition_by.is_empty() {
        return u64::MAX;
    }
    let Some(from) = &select.from else {
        return u64::MAX;
    };
    let Some(stats) = stats else {
        return u64::MAX;
    };
    let schema = from
        .schema
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(current_db);
    let Some(table) = stats.table(schema, from.resolve_name()) else {
        return u64::MAX;
    };
    // Product of partition-column NDVs (independence); clamp to row count.
    let mut ndv = 1u64;
    for expr in &win.spec.partition_by {
        let ExprNode::Column(c) = expr else {
            return u64::MAX;
        };
        let Some(col) = table.column(&c.name) else {
            return u64::MAX;
        };
        if col.ndv == 0 {
            return 1;
        }
        ndv = ndv.saturating_mul(col.ndv);
    }
    ndv.min(table.count.max(1))
}

fn extract_window_outer(expr: &ExprNode) -> (Option<&WindowFuncExpr>, Option<(Op, &ExprNode)>) {
    match expr {
        ExprNode::Window(w) => (Some(w), None),
        ExprNode::Binary(bin) => {
            if let ExprNode::Window(w) = bin.left.as_ref() {
                (Some(w), Some((bin.op, bin.right.as_ref())))
            } else if let ExprNode::Window(w) = bin.right.as_ref() {
                (Some(w), Some((bin.op, bin.left.as_ref())))
            } else {
                (None, None)
            }
        }
        _ => (None, None),
    }
}

/// TiDB `DeriveTopNFromWindow`: when a filter directly above a `row_number()`
/// window bounds the row number (`rn <= N` / `rn < N`), the window can never
/// see more than `N` rows, so a `TopN N` (or `Limit N` without an ORDER BY)
/// goes below it. Returns the row bound.
///
/// Applies only to a single plain `row_number()` field with no `PARTITION BY`
/// (TiDB's partitioned form needs a cop `TopN` the executor does not have yet).
/// The filter may sit in the same query block or, for a derived table, in the
/// outer query (`hint`).
fn derived_window_limit(
    select: &SelectStmt,
    win: Option<&WindowFuncExpr>,
    win_col: usize,
    shape: &WindowShape,
    child_is_scan: bool,
    partitioned_ok: bool,
    local_bound: Option<u64>,
) -> Option<u64> {
    if !super::planbuilder::derive_topn() {
        return None;
    }
    let win = win?;
    if !win.name.eq_ignore_ascii_case("row_number") || !win.args.is_empty() {
        return None;
    }
    // Exactly one window function in the select list.
    let windows = select
        .fields
        .iter()
        .filter(|field| matches!(field.expr, ExprNode::Window(_)))
        .count();
    if windows != 1 {
        return None;
    }
    // TiDB `windowIsTopN`: the window's child must be a data source.
    if !child_is_scan {
        return None;
    }
    // Ranking over a partition needs a per-partition `TopN`; TiDB derives it
    // only when `partition by` is a prefix of the clustered index.
    if !shape.part_qual.is_empty() && !partitioned_ok {
        return None;
    }
    // A non-column ORDER BY key has no `by_info` to print.
    if shape.has_order && shape.topn_by_info.is_empty() {
        return None;
    }
    if let Some(bound) = local_bound {
        return Some(bound);
    }
    let (hint_col, bound) = super::planbuilder::derive_window_hint()?;
    (hint_col == win_col).then_some(bound)
}

/// The `row_number()` bound in `selection` (`rn <= 3` / `rn < 3`), when the
/// filter is a single conjunct on the window's result column.
pub(crate) fn window_row_bound(selection: &ExprNode, win_col: usize) -> Option<u64> {
    window_row_bound_filtered(selection, |column| {
        column.schema.is_none()
            && column.table.is_none()
            && column.name == format!("Column#{win_col}")
    })
}

/// Same bound, but the outer query still names the window column by its
/// derived-table alias (`DT.rownumber`): a plain statement is not rewritten
/// the way EXPLAIN rewrites its predicates, so the hint lookup has to accept
/// the alias too.
pub(crate) fn window_row_bound_for_alias(
    selection: &ExprNode,
    win_col: usize,
    alias: Option<&str>,
) -> Option<u64> {
    window_row_bound_filtered(selection, |column| {
        (column.schema.is_none()
            && column.table.is_none()
            && column.name == format!("Column#{win_col}"))
            || alias
                .is_some_and(|alias| !alias.is_empty() && column.name.eq_ignore_ascii_case(alias))
    })
}

fn window_row_bound_filtered(
    selection: &ExprNode,
    is_window_column: impl Fn(&sealdb_parser::ast::expressions::ColumnNameExpr) -> bool,
) -> Option<u64> {
    let conjuncts = selection.split_cnf();
    if conjuncts.len() != 1 {
        return None;
    }
    let ExprNode::Binary(bin) = &conjuncts[0] else {
        return None;
    };
    // Only `rn <op> constant` (`3 >= rn` is not rewritten by TiDB).
    let ExprNode::Column(column) = bin.left.as_ref() else {
        return None;
    };
    if !is_window_column(column) {
        return None;
    }
    if !matches!(bin.op, Op::Lt | Op::Le) {
        return None;
    }
    let value = bin.right.const_datum()?.as_f64().ok()?;
    if !value.is_finite() {
        return None;
    }
    // `rn <= v` keeps floor(v) rows, `rn < v` keeps ceil(v) - 1.
    let count = match bin.op {
        Op::Le => value.floor(),
        Op::Lt => value.ceil() - 1.0,
        _ => return None,
    };
    (count >= 1.0 && count.is_finite()).then_some(count as u64)
}
