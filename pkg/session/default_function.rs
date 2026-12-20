//! SQL `DEFAULT(col)` expression resolution.
//!
//! `DEFAULT(col)` is accepted in `SELECT` / `UPDATE` / `DELETE` expressions (not
//! only in an `INSERT` values list). TiDB replaces it during planning with the
//! referenced column's default value expression:
//!
//! * a base-table column resolves to its stored `default_expr` (or `NULL` when
//!   the column has no default);
//! * a derived-table / CTE output that directly aliases a base column keeps that
//!   column's default, while a computed output expression has no default and
//!   raises 1364;
//! * an unqualified column falls back to an enclosing query block (correlated
//!   subquery) when the current block does not declare it;
//! * an unknown column raises 1054 and an ambiguous one raises 1052.

use sealdb_errno::{ERR_AMBIGUOUS_COLUMN, ERR_BAD_FIELD, ERR_FIELD_NOT_DEFAULT, Error, Result};
use sealdb_infoschema::InfoSchema;
use sealdb_parser::ast::Statement;
use sealdb_parser::ast::ddl::TableName;
use sealdb_parser::ast::dml::{
    ByItem, CommonTableExpression, DeleteStmt, ResultSetNode, SelectStmt, SetOprStmt, UpdateStmt,
    WithClause,
};
use sealdb_parser::ast::expressions::{ColumnNameExpr, ExprNode, ValueExpr};
use sealdb_types::Datum;

#[derive(Clone)]
enum ColumnDefault {
    /// The stored SQL default text (`None` for nullable-no-default → `NULL`).
    Value(Option<String>),
    /// The output is computed (or otherwise not a base column): 1364.
    NotDefaultable,
}

#[derive(Clone)]
struct OutputColumn {
    name: String,
    default: ColumnDefault,
}

#[derive(Clone)]
struct TableColumns {
    /// Table alias visible to qualified column references.
    alias: String,
    columns: Vec<OutputColumn>,
}

#[derive(Clone, Default)]
struct Scope {
    tables: Vec<TableColumns>,
}

/// Resolution environment while rewriting one query block.
struct RewriteCtx {
    /// Enclosing scopes, innermost last. The current block pushes its own scope
    /// before rewriting expressions.
    scopes: Vec<Scope>,
    /// CTEs visible to the current query block (outer CTEs followed by the
    /// block's own `WITH` entries).
    ctes: Vec<CommonTableExpression>,
}

pub(crate) fn rewrite_default_functions(
    stmt: &mut Statement,
    is: &InfoSchema,
    current_db: &str,
) -> Result<()> {
    let ctx = RewriteCtx {
        scopes: Vec::new(),
        ctes: Vec::new(),
    };
    rewrite_statement(stmt, &ctx, is, current_db)
}

fn rewrite_statement(
    stmt: &mut Statement,
    ctx: &RewriteCtx,
    is: &InfoSchema,
    current_db: &str,
) -> Result<()> {
    match stmt {
        Statement::Select(select) => rewrite_select(select, ctx, is, current_db),
        Statement::SetOpr(set) => rewrite_set_opr(set, ctx, is, current_db),
        Statement::Update(update) => rewrite_update(update, ctx, is, current_db),
        Statement::Delete(delete) => rewrite_delete(delete, ctx, is, current_db),
        Statement::Explain(explain) => rewrite_statement(&mut explain.stmt, ctx, is, current_db),
        _ => Ok(()),
    }
}

fn merge_ctes(ctx: &RewriteCtx, with: Option<&WithClause>) -> Vec<CommonTableExpression> {
    let mut ctes = ctx.ctes.clone();
    if let Some(with) = with {
        ctes.extend(with.ctes.iter().cloned());
    }
    ctes
}

fn rewrite_with_bodies(
    with: &mut WithClause,
    ctx: &RewriteCtx,
    is: &InfoSchema,
    current_db: &str,
) -> Result<()> {
    let mut preceding = ctx.ctes.clone();
    for cte in &mut with.ctes {
        let body_ctx = RewriteCtx {
            scopes: ctx.scopes.clone(),
            ctes: preceding.clone(),
        };
        rewrite_select(&mut cte.query, &body_ctx, is, current_db)?;
        for (_, arm) in &mut cte.set_rest {
            rewrite_select(arm, &body_ctx, is, current_db)?;
        }
        if let Some((_, rec)) = &mut cte.recursive {
            rewrite_select(rec, &body_ctx, is, current_db)?;
        }
        for (_, rec) in &mut cte.recursive_rest {
            rewrite_select(rec, &body_ctx, is, current_db)?;
        }
        preceding.push(cte.clone());
    }
    Ok(())
}

fn is_default_call(expr: &ExprNode) -> bool {
    matches!(expr, ExprNode::Func(func)
        if func.name.eq_ignore_ascii_case("default") && func.args.len() == 1)
}

fn rewrite_select(
    select: &mut SelectStmt,
    ctx: &RewriteCtx,
    is: &InfoSchema,
    current_db: &str,
) -> Result<()> {
    if let Some(with) = select.with.as_mut() {
        rewrite_with_bodies(with, ctx, is, current_db)?;
    }
    let ctes = merge_ctes(ctx, select.with.as_ref());
    let scope = build_scope_from_select(select, &ctes, is, current_db, &mut Vec::new());
    let mut local = RewriteCtx {
        scopes: ctx.scopes.clone(),
        ctes,
    };
    local.scopes.push(scope);

    for field in &mut select.fields {
        // An unaliased `DEFAULT(col)` keeps its original SQL text as the
        // result column label even though the value becomes a literal.
        let default_label = if field.as_name.is_none() && is_default_call(&field.expr) {
            Some(
                field
                    .orig_text
                    .clone()
                    .unwrap_or_else(|| field.expr.restore_string()),
            )
        } else {
            None
        };
        rewrite_expr(&mut field.expr, &local, is, current_db)?;
        if let Some(label) = default_label {
            field.as_name = Some(label);
        }
    }
    if let Some(selection) = select.selection.as_mut() {
        rewrite_expr(selection, &local, is, current_db)?;
    }
    for expr in &mut select.group_by {
        rewrite_expr(expr, &local, is, current_db)?;
    }
    if let Some(having) = select.having.as_mut() {
        rewrite_expr(having, &local, is, current_db)?;
    }
    rewrite_order_by(&mut select.order_by, &local, is, current_db)?;
    for join in &mut select.joins {
        rewrite_expr(&mut join.on, &local, is, current_db)?;
    }
    Ok(())
}

fn rewrite_set_opr(
    set: &mut SetOprStmt,
    ctx: &RewriteCtx,
    is: &InfoSchema,
    current_db: &str,
) -> Result<()> {
    if let Some(with) = set.with.as_mut() {
        rewrite_with_bodies(with, ctx, is, current_db)?;
    }
    let ctes = merge_ctes(ctx, set.with.as_ref());
    let local = RewriteCtx {
        scopes: ctx.scopes.clone(),
        ctes,
    };
    rewrite_select(&mut set.first, &local, is, current_db)?;
    for (_, select) in &mut set.rest {
        rewrite_select(select, &local, is, current_db)?;
    }
    rewrite_order_by(&mut set.order_by, &local, is, current_db)?;
    Ok(())
}

fn rewrite_update(
    update: &mut UpdateStmt,
    ctx: &RewriteCtx,
    is: &InfoSchema,
    current_db: &str,
) -> Result<()> {
    if let Some(with) = update.with.as_mut() {
        rewrite_with_bodies(with, ctx, is, current_db)?;
    }
    let ctes = merge_ctes(ctx, update.with.as_ref());
    let mut tables = vec![update.table.clone()];
    if let Some(join) = &update.join {
        tables.push(join.right.clone());
    }
    for join in &update.additional_joins {
        tables.push(join.right.clone());
    }
    let scope = build_scope_from_tables(&tables, &ctes, is, current_db, &mut Vec::new());
    let mut local = RewriteCtx {
        scopes: ctx.scopes.clone(),
        ctes,
    };
    local.scopes.push(scope);

    for assignment in &mut update.list {
        // `UPDATE gen_col = DEFAULT(gen_col)` must stay a bare `DEFAULT(...)`
        // for the executor's generated-column recompute path; rewriting it to
        // the generated column's (absent) default raises 3105.
        if update_defaults_generated_self(assignment, &tables, is, current_db) {
            continue;
        }
        rewrite_expr(&mut assignment.expr, &local, is, current_db)?;
    }
    if let Some(selection) = update.selection.as_mut() {
        rewrite_expr(selection, &local, is, current_db)?;
    }
    if let Some(where_clause) = update.check_option_where.as_mut() {
        rewrite_expr(where_clause, &local, is, current_db)?;
    }
    rewrite_order_by(&mut update.order_by, &local, is, current_db)?;
    if let Some(join) = update.join.as_mut() {
        rewrite_expr(&mut join.on, &local, is, current_db)?;
    }
    for join in &mut update.additional_joins {
        rewrite_expr(&mut join.on, &local, is, current_db)?;
    }
    Ok(())
}

/// True when `assignment` is `gen_col = DEFAULT(gen_col)` for a generated
/// column of its target table.
fn update_defaults_generated_self(
    assignment: &sealdb_parser::ast::dml::Assignment,
    tables: &[TableName],
    is: &InfoSchema,
    current_db: &str,
) -> bool {
    let ExprNode::Func(func) = &assignment.expr else {
        return false;
    };
    if !func.name.eq_ignore_ascii_case("default") || func.args.len() != 1 {
        return false;
    }
    let ExprNode::Column(arg) = &func.args[0] else {
        return false;
    };
    if !arg.name.eq_ignore_ascii_case(&assignment.column) {
        return false;
    }
    if let (Some(arg_table), Some(target_table)) =
        (arg.table.as_deref(), assignment.table.as_deref())
        && !arg_table.eq_ignore_ascii_case(target_table)
    {
        return false;
    }
    tables
        .iter()
        .filter(|table| match assignment.table.as_deref() {
            Some(target) => {
                table.name.eq_ignore_ascii_case(target)
                    || table
                        .physical
                        .as_deref()
                        .is_some_and(|physical| physical.eq_ignore_ascii_case(target))
                    || table.resolve_name().eq_ignore_ascii_case(target)
            }
            None => true,
        })
        .any(|table| {
            let (schema, name) = table.qualified(current_db);
            is.table_by_name(&schema, &name).is_some_and(|info| {
                info.columns.iter().any(|col| {
                    col.name.o().eq_ignore_ascii_case(&assignment.column)
                        && col.generated_expr.is_some()
                })
            })
        })
}

fn rewrite_delete(
    delete: &mut DeleteStmt,
    ctx: &RewriteCtx,
    is: &InfoSchema,
    current_db: &str,
) -> Result<()> {
    if let Some(with) = delete.with.as_mut() {
        rewrite_with_bodies(with, ctx, is, current_db)?;
    }
    let ctes = merge_ctes(ctx, delete.with.as_ref());
    let mut tables = vec![delete.table.clone()];
    if let Some(join) = &delete.join {
        tables.push(join.right.clone());
    }
    for join in &delete.additional_joins {
        tables.push(join.right.clone());
    }
    let scope = build_scope_from_tables(&tables, &ctes, is, current_db, &mut Vec::new());
    let mut local = RewriteCtx {
        scopes: ctx.scopes.clone(),
        ctes,
    };
    local.scopes.push(scope);

    if let Some(selection) = delete.selection.as_mut() {
        rewrite_expr(selection, &local, is, current_db)?;
    }
    rewrite_order_by(&mut delete.order_by, &local, is, current_db)?;
    if let Some(join) = delete.join.as_mut() {
        rewrite_expr(&mut join.on, &local, is, current_db)?;
    }
    for join in &mut delete.additional_joins {
        rewrite_expr(&mut join.on, &local, is, current_db)?;
    }
    Ok(())
}

fn rewrite_order_by(
    order_by: &mut [ByItem],
    ctx: &RewriteCtx,
    is: &InfoSchema,
    current_db: &str,
) -> Result<()> {
    for item in order_by {
        rewrite_expr(&mut item.expr, ctx, is, current_db)?;
    }
    Ok(())
}

fn rewrite_expr(
    expr: &mut ExprNode,
    ctx: &RewriteCtx,
    is: &InfoSchema,
    current_db: &str,
) -> Result<()> {
    if let ExprNode::Func(func) = expr
        && func.name.eq_ignore_ascii_case("default")
        && func.args.len() == 1
        && let ExprNode::Column(column) = &func.args[0]
    {
        let replacement = resolve_default_call(column, ctx)?;
        *expr = replacement;
        return Ok(());
    }

    match expr {
        ExprNode::Value(_) | ExprNode::Column(_) => {}
        ExprNode::Func(func) => {
            for arg in &mut func.args {
                rewrite_expr(arg, ctx, is, current_db)?;
            }
            for (arg, _) in &mut func.order_by {
                rewrite_expr(arg, ctx, is, current_db)?;
            }
        }
        ExprNode::Binary(binary) => {
            rewrite_expr(&mut binary.left, ctx, is, current_db)?;
            rewrite_expr(&mut binary.right, ctx, is, current_db)?;
        }
        ExprNode::Unary(unary) => rewrite_expr(&mut unary.expr, ctx, is, current_db)?,
        ExprNode::Cast(cast) => rewrite_expr(&mut cast.expr, ctx, is, current_db)?,
        ExprNode::Exists(exists) => rewrite_result_set(&mut exists.query, ctx, is, current_db)?,
        ExprNode::InSubquery(in_subquery) => {
            rewrite_expr(&mut in_subquery.expr, ctx, is, current_db)?;
            rewrite_result_set(&mut in_subquery.query, ctx, is, current_db)?;
        }
        ExprNode::InList(in_list) => {
            rewrite_expr(&mut in_list.expr, ctx, is, current_db)?;
            for item in &mut in_list.list {
                rewrite_expr(item, ctx, is, current_db)?;
            }
        }
        ExprNode::Between(between) => {
            rewrite_expr(&mut between.expr, ctx, is, current_db)?;
            rewrite_expr(&mut between.low, ctx, is, current_db)?;
            rewrite_expr(&mut between.high, ctx, is, current_db)?;
        }
        ExprNode::Like(like) => {
            rewrite_expr(&mut like.expr, ctx, is, current_db)?;
            rewrite_expr(&mut like.pattern, ctx, is, current_db)?;
        }
        ExprNode::IsNull(is_null) => rewrite_expr(&mut is_null.expr, ctx, is, current_db)?,
        ExprNode::Case(case) => {
            if let Some(operand) = case.operand.as_mut() {
                rewrite_expr(operand, ctx, is, current_db)?;
            }
            for (when, then) in &mut case.when_then {
                rewrite_expr(when, ctx, is, current_db)?;
                rewrite_expr(then, ctx, is, current_db)?;
            }
            if let Some(else_expr) = case.else_expr.as_mut() {
                rewrite_expr(else_expr, ctx, is, current_db)?;
            }
        }
        ExprNode::ScalarSubquery(subquery) => {
            rewrite_result_set(&mut subquery.query, ctx, is, current_db)?;
        }
        ExprNode::QuantifiedCmp(quantified) => {
            rewrite_expr(&mut quantified.expr, ctx, is, current_db)?;
            rewrite_result_set(&mut quantified.query, ctx, is, current_db)?;
        }
        ExprNode::Window(window) => {
            for arg in &mut window.args {
                rewrite_expr(arg, ctx, is, current_db)?;
            }
            for expr in &mut window.spec.partition_by {
                rewrite_expr(expr, ctx, is, current_db)?;
            }
            rewrite_order_by(&mut window.spec.order_by, ctx, is, current_db)?;
        }
        ExprNode::Row(row) => {
            for item in &mut row.exprs {
                rewrite_expr(item, ctx, is, current_db)?;
            }
        }
    }
    Ok(())
}

fn rewrite_result_set(
    result: &mut ResultSetNode,
    ctx: &RewriteCtx,
    is: &InfoSchema,
    current_db: &str,
) -> Result<()> {
    match result {
        ResultSetNode::Select(select) => rewrite_select(select, ctx, is, current_db),
        ResultSetNode::SetOpr(set) => rewrite_set_opr(set, ctx, is, current_db),
    }
}

fn resolve_default_call(column: &ColumnNameExpr, ctx: &RewriteCtx) -> Result<ExprNode> {
    let found = lookup_column_in_scopes(column, &ctx.scopes)?;
    let (column_name, default) = found;
    match default {
        ColumnDefault::Value(Some(text)) => {
            let parsed =
                sealdb_parser::sqlparser_bridge::lower::parse_expr(&text).map_err(|err| {
                    Error::new(
                        ERR_BAD_FIELD,
                        format!("Invalid default expression for '{}': {err}", column.name),
                    )
                })?;
            Ok(parsed)
        }
        ColumnDefault::Value(None) => Ok(ExprNode::Value(ValueExpr { datum: Datum::Null })),
        ColumnDefault::NotDefaultable => Err(Error::new(
            ERR_FIELD_NOT_DEFAULT,
            format!("Field '{}' doesn't have a default value", column_name),
        )),
    }
}

fn lookup_column_in_scopes(
    column: &ColumnNameExpr,
    scopes: &[Scope],
) -> Result<(String, ColumnDefault)> {
    for scope in scopes.iter().rev() {
        let mut found: Option<(String, ColumnDefault)> = None;
        for table in &scope.tables {
            if let Some(qualifier) = &column.table
                && !table.alias.eq_ignore_ascii_case(qualifier)
            {
                continue;
            }
            for col in &table.columns {
                if col.name.eq_ignore_ascii_case(&column.name) {
                    if found.is_some() {
                        return Err(Error::new(
                            ERR_AMBIGUOUS_COLUMN,
                            format!("Column '{}' in field list is ambiguous", column.name),
                        ));
                    }
                    found = Some((col.name.clone(), col.default.clone()));
                }
            }
        }
        if let Some(found) = found {
            return Ok(found);
        }
    }
    let display = match &column.table {
        Some(table) => format!("{table}.{}", column.name),
        None => column.name.clone(),
    };
    Err(Error::new(
        ERR_BAD_FIELD,
        format!("Unknown column '{display}' in 'field list'"),
    ))
}

fn build_scope_from_select(
    select: &SelectStmt,
    ctes: &[CommonTableExpression],
    is: &InfoSchema,
    current_db: &str,
    stack: &mut Vec<String>,
) -> Scope {
    let tables: Vec<TableName> = select.join_tables().into_iter().cloned().collect();
    build_scope_from_tables(&tables, ctes, is, current_db, stack)
}

fn build_scope_from_tables(
    tables: &[TableName],
    ctes: &[CommonTableExpression],
    is: &InfoSchema,
    current_db: &str,
    stack: &mut Vec<String>,
) -> Scope {
    Scope {
        tables: tables
            .iter()
            .map(|table| build_table_columns(table, ctes, is, current_db, stack))
            .collect(),
    }
}

fn build_table_columns(
    table: &TableName,
    ctes: &[CommonTableExpression],
    is: &InfoSchema,
    current_db: &str,
    stack: &mut Vec<String>,
) -> TableColumns {
    let alias = table.name.clone();
    if table.schema.is_none() {
        let lookup = table.resolve_name();
        if let Some(cte) = ctes
            .iter()
            .rev()
            .find(|cte| cte.name.eq_ignore_ascii_case(lookup))
        {
            let columns = cte_output_columns(cte, ctes, is, current_db, stack);
            return TableColumns { alias, columns };
        }
    }
    let (schema, name) = table.qualified(current_db);
    let columns = is
        .table_by_name(&schema, &name)
        .map(|info| {
            info.columns
                .iter()
                .filter(|col| !col.hidden)
                .map(|col| OutputColumn {
                    name: col.name.o().to_string(),
                    default: ColumnDefault::Value(col.default_expr.clone()),
                })
                .collect()
        })
        .unwrap_or_default();
    TableColumns { alias, columns }
}

fn cte_output_columns(
    cte: &CommonTableExpression,
    ctes: &[CommonTableExpression],
    is: &InfoSchema,
    current_db: &str,
    stack: &mut Vec<String>,
) -> Vec<OutputColumn> {
    if stack
        .iter()
        .any(|name| name.eq_ignore_ascii_case(&cte.name))
    {
        return cte
            .col_name_list
            .iter()
            .map(|name| OutputColumn {
                name: name.clone(),
                default: ColumnDefault::NotDefaultable,
            })
            .collect();
    }
    stack.push(cte.name.clone());
    let mut columns = output_columns_from_select(&cte.query, ctes, is, current_db, stack);
    stack.pop();
    if !cte.col_name_list.is_empty() {
        let mut renamed = Vec::with_capacity(cte.col_name_list.len());
        for (index, name) in cte.col_name_list.iter().enumerate() {
            let default = columns
                .get(index)
                .map(|col| col.default.clone())
                .unwrap_or(ColumnDefault::NotDefaultable);
            renamed.push(OutputColumn {
                name: name.clone(),
                default,
            });
        }
        columns = renamed;
    }
    columns
}

fn output_columns_from_select(
    select: &SelectStmt,
    ctes: &[CommonTableExpression],
    is: &InfoSchema,
    current_db: &str,
    stack: &mut Vec<String>,
) -> Vec<OutputColumn> {
    let scope = build_scope_from_select(select, ctes, is, current_db, stack);
    let mut out = Vec::new();
    for field in &select.fields {
        if field.expr.is_star_marker() {
            for table in &scope.tables {
                out.extend(table.columns.iter().cloned());
            }
            continue;
        }
        let name = field.as_name.clone().unwrap_or_else(|| field.expr.name());
        let default = match &field.expr {
            ExprNode::Column(column) => {
                lookup_column_in_scope(column, &scope).unwrap_or(ColumnDefault::NotDefaultable)
            }
            _ => ColumnDefault::NotDefaultable,
        };
        out.push(OutputColumn { name, default });
    }
    out
}

fn lookup_column_in_scope(column: &ColumnNameExpr, scope: &Scope) -> Option<ColumnDefault> {
    let mut found = None;
    for table in &scope.tables {
        if let Some(qualifier) = &column.table
            && !table.alias.eq_ignore_ascii_case(qualifier)
        {
            continue;
        }
        for col in &table.columns {
            if col.name.eq_ignore_ascii_case(&column.name) {
                if found.is_some() {
                    return None;
                }
                found = Some(col.default.clone());
            }
        }
    }
    found
}
