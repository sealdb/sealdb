use crate::create_table::{build_table_info, columns_from_select};
use crate::table::resolve_name;
use sealdb_errno::{
    ERR_BAD_DB, ERR_DEFINER_TOO_LONG, ERR_NO_SUCH_TABLE, ERR_TABLE_EXISTS, ERR_VIEW_INVALID,
    ERR_VIEW_INVALID_TABLE, ERR_VIEW_SELECT_VARIABLE, ERR_VIEW_WRONG_LIST, ERR_WRONG_OBJECT, Error,
    Result,
};
use sealdb_infoschema::InfoSchema;
use sealdb_meta::{Mutator, TableInfo, ViewInfo};
use sealdb_parser::Parser;
use sealdb_parser::ast::expressions::{ColumnNameExpr, ExprNode};
use sealdb_parser::ast::{
    CreateTableStmt, CreateViewStmt, SelectField, SelectStmt, SetOprStmt, Statement,
};
use sealdb_parser::format::RestoreCtx;
use sealdb_parser::model::CIStr;
use std::collections::HashMap;

/// Whether a restored SELECT body references a variable (`@v`, `@@global.x`)
/// outside string literals. Used for the 1351 VIEW check.
fn sql_has_variable(sql: &str) -> bool {
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            // Only string literals hide variables; backticked identifiers are
            // how the bridge renders `@@global.x` (`` `@@global`.`x` ``).
            b'\'' | b'"' => {
                let quote = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == quote {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'@' => return true,
            _ => i += 1,
        }
    }
    false
}

/// Walk the tables referenced by a view body and reject missing tables — and
/// views whose own bodies no longer resolve — with 1146. TiDB materializes the
/// whole view chain, so a nested invalid view fails the outer CREATE too.
fn validate_select_references(
    is: &InfoSchema,
    select: &SelectStmt,
    current_db: &str,
    excluded: Option<(&str, &str)>,
    chain: &mut Vec<String>,
) -> Result<()> {
    let cte_names: Vec<String> = select
        .with
        .as_ref()
        .map(|with| with.ctes.iter().map(|cte| cte.name.clone()).collect())
        .unwrap_or_default();
    for table in select.join_tables() {
        let (schema, name) = table.qualified(current_db);
        if schema.is_empty() {
            continue;
        }
        if cte_names.iter().any(|c| c.eq_ignore_ascii_case(&name)) {
            continue;
        }
        if excluded.is_some_and(|(es, en)| {
            es.eq_ignore_ascii_case(&schema) && en.eq_ignore_ascii_case(&name)
        }) {
            return Err(Error::new(
                ERR_NO_SUCH_TABLE,
                format!("Table '{schema}.{name}' doesn't exist"),
            ));
        }
        let Some(info) = is.table_by_name(&schema, &name) else {
            return Err(Error::new(
                ERR_NO_SUCH_TABLE,
                format!("Table '{schema}.{name}' doesn't exist"),
            ));
        };
        let Some(view) = &info.view else {
            continue;
        };
        let key = format!(
            "{}.{}",
            schema.to_ascii_lowercase(),
            name.to_ascii_lowercase()
        );
        if chain.len() >= 64 || chain.iter().any(|seen| seen == &key) {
            continue;
        }
        let parsed = Parser::new().parse_one_stmt(&view.select_stmt)?;
        chain.push(key);
        let result = match &parsed {
            Statement::Select(inner) => {
                validate_select_references(is, inner, &schema, excluded, chain)
            }
            Statement::SetOpr(set) => validate_set_references(is, set, &schema, excluded, chain),
            _ => Ok(()),
        };
        chain.pop();
        result?;
    }
    Ok(())
}

fn validate_set_references(
    is: &InfoSchema,
    set: &SetOprStmt,
    current_db: &str,
    excluded: Option<(&str, &str)>,
    chain: &mut Vec<String>,
) -> Result<()> {
    validate_select_references(is, &set.first, current_db, excluded, chain)?;
    for (_, arm) in &set.rest {
        validate_select_references(is, arm, current_db, excluded, chain)?;
    }
    Ok(())
}

fn validate_view_references(
    is: &InfoSchema,
    stmt: &CreateViewStmt,
    current_db: &str,
    excluded: Option<(&str, &str)>,
) -> Result<()> {
    let mut chain = Vec::new();
    validate_select_references(is, &stmt.select, current_db, excluded, &mut chain)?;
    if let Some(set) = &stmt.select_set {
        for (_, arm) in &set.rest {
            validate_select_references(is, arm, current_db, excluded, &mut chain)?;
        }
    }
    Ok(())
}

/// Reject view definers whose user/host exceed MySQL limits (1470).
fn validate_definer(definer: &str) -> Result<()> {
    if definer.eq_ignore_ascii_case("CURRENT_USER") {
        return Ok(());
    }
    let plain = definer.replace('`', "");
    let Some((user, host)) = plain.split_once('@') else {
        return Ok(());
    };
    let (user_len, host_len) = (user.chars().count(), host.chars().count());
    // TiDB `ErrWrongStringLength`: `String '%.70s' is too long for <part>`.
    if user_len > 32 {
        return Err(Error::new(
            ERR_DEFINER_TOO_LONG,
            format!(
                "String '{}' is too long for user name (should be no longer than 32)",
                user.chars().take(70).collect::<String>()
            ),
        ));
    }
    if host_len > 255 {
        return Err(Error::new(
            ERR_DEFINER_TOO_LONG,
            format!(
                "String '{}' is too long for host name (should be no longer than 255)",
                host.chars().take(70).collect::<String>()
            ),
        ));
    }
    Ok(())
}

/// Does the view body read a table `AS OF TIMESTAMP` (stale read)?
fn select_has_stale_read(select: &SelectStmt) -> bool {
    if select.join_tables().iter().any(|t| t.as_of_ts.is_some()) {
        return true;
    }
    if let Some(with) = &select.with {
        for cte in &with.ctes {
            if select_has_stale_read(&cte.query)
                || cte
                    .set_rest
                    .iter()
                    .any(|(_, arm)| select_has_stale_read(arm))
            {
                return true;
            }
        }
    }
    false
}

/// One `FROM` source used when expanding `*` in a view body.
struct ViewSource {
    /// Qualifier written in front of expanded columns.
    schema: Option<String>,
    table: Option<String>,
    /// Names a qualified star may use to reference this source.
    names: Vec<String>,
    columns: Vec<String>,
}

fn view_sources(
    is: &InfoSchema,
    select: &SelectStmt,
    current_db: &str,
    scope: &HashMap<String, Vec<String>>,
) -> Result<Vec<ViewSource>> {
    let mut sources = Vec::new();
    for table in select.join_tables() {
        let physical = table.resolve_name();
        if let Some(cols) = scope.get(&physical.to_ascii_lowercase()) {
            sources.push(ViewSource {
                schema: None,
                table: Some(table.name.clone()),
                names: vec![table.name.clone()],
                columns: cols.clone(),
            });
            continue;
        }
        let (schema, name) = table.qualified(current_db);
        let info = is.table_by_name(&schema, &name).ok_or_else(|| {
            Error::new(
                ERR_NO_SUCH_TABLE,
                format!("Table '{schema}.{name}' doesn't exist"),
            )
        })?;
        let columns = info
            .columns
            .iter()
            .map(|col| col.name.o().to_string())
            .collect();
        if table.physical.is_some() {
            sources.push(ViewSource {
                schema: None,
                table: Some(table.name.clone()),
                names: vec![table.name.clone()],
                columns,
            });
        } else {
            sources.push(ViewSource {
                schema: Some(schema),
                table: Some(name.clone()),
                names: vec![table.name.clone(), name],
                columns,
            });
        }
    }
    Ok(sources)
}

/// TiDB `buildProjection` (`AsViewSchema`): a duplicated *anonymous* field (a
/// literal / expression with no `AS`) is renamed `Name_exp_<name>` then
/// `Name_exp_<n>_<name>`. Fields with an explicit alias or a plain column
/// reference reserve their name first, so `select 't','t',1 as t` yields
/// `Name_exp_t, Name_exp_1_t, t`. The printed view body keeps the renamed
/// aliases too; only the column list additionally drops names that cannot be
/// column identifiers (see [`cap_view_field_names`]).
fn dedup_view_anonymous_fields(select: &mut SelectStmt) {
    // `field.Text()` without the `name_exp_<pos>` fallback of
    // `select_field_name`: a 65-character literal still names the view body
    // alias after its own text in TiDB, and only the column list falls back.
    let names: Vec<String> = select
        .fields
        .iter()
        .map(|field| {
            if let Some(name) = field.as_name.as_deref().filter(|n| !n.is_empty()) {
                return name.to_string();
            }
            match &field.expr {
                ExprNode::Column(_) | ExprNode::Value(_) => field.expr.name(),
                _ => field
                    .orig_text
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| field.expr.name()),
            }
        })
        .collect();
    let anonymous: Vec<bool> = select
        .fields
        .iter()
        .map(|field| {
            field.as_name.as_deref().is_none_or(|n| n.is_empty())
                && !matches!(field.expr, ExprNode::Column(_))
        })
        .collect();
    let mut dedup: HashMap<String, usize> = HashMap::new();
    for (i, field) in select.fields.iter_mut().enumerate() {
        field.as_name = Some(names[i].clone());
        if anonymous[i] {
            continue;
        }
        dedup.insert(names[i].to_ascii_lowercase(), 0);
    }
    for (i, field) in select.fields.iter_mut().enumerate() {
        if !anonymous[i] {
            continue;
        }
        let original = names[i].clone();
        if let Some(dup) = dedup.get(&original.to_ascii_lowercase()).copied() {
            let renamed = if dup == 0 {
                format!("Name_exp_{original}")
            } else {
                format!("Name_exp_{dup}_{original}")
            };
            field.as_name = Some(renamed);
            dedup.insert(original.to_ascii_lowercase(), dup + 1);
        } else {
            dedup.insert(original.to_ascii_lowercase(), 0);
        }
    }
}

/// TiDB's view column list falls back to `name_exp_<position>` (1-based) for a
/// field whose name cannot be a column identifier: TiDB accepts at most 64
/// characters there, while the printed body keeps the full derived alias.
fn cap_view_field_names(select: &mut SelectStmt) {
    for (i, field) in select.fields.iter_mut().enumerate() {
        let Some(name) = field.as_name.as_deref() else {
            continue;
        };
        if name.is_empty() || name.len() > 64 {
            field.as_name = Some(format!("name_exp_{}", i + 1));
        }
    }
}

/// Expand `*` / `t.*` into an explicit, schema-qualified select list the way
/// TiDB stores a view definition.
fn expand_view_stars(is: &InfoSchema, select: &mut SelectStmt, current_db: &str) -> Result<()> {
    expand_view_stars_scoped(is, select, current_db, &HashMap::new())
}

fn expand_view_stars_scoped(
    is: &InfoSchema,
    select: &mut SelectStmt,
    current_db: &str,
    outer: &HashMap<String, Vec<String>>,
) -> Result<()> {
    let mut scope = outer.clone();
    if let Some(with) = &mut select.with {
        for cte in with.ctes.iter_mut() {
            expand_view_stars_scoped(is, &mut cte.query, current_db, &scope)?;
            for (_, arm) in cte.set_rest.iter_mut() {
                expand_view_stars_scoped(is, arm, current_db, &scope)?;
            }
            let mut names: Vec<String> = cte
                .query
                .fields
                .iter()
                .enumerate()
                .map(|(i, field)| crate::create_table::select_field_name(field, i))
                .collect();
            if !cte.col_name_list.is_empty() && cte.col_name_list.len() == names.len() {
                names = cte.col_name_list.clone();
            }
            // The recursive arms may refer to the CTE itself, so register its
            // output columns before expanding them.
            scope.insert(cte.name.to_ascii_lowercase(), names);
            if let Some((_, rec)) = &mut cte.recursive {
                expand_view_stars_scoped(is, rec, current_db, &scope)?;
            }
            for (_, rec) in cte.recursive_rest.iter_mut() {
                expand_view_stars_scoped(is, rec, current_db, &scope)?;
            }
        }
    }
    let sources = view_sources(is, select, current_db, &scope)?;
    let mut fields = Vec::with_capacity(select.fields.len());
    for field in &select.fields {
        if field.expr.is_star_marker() {
            for source in &sources {
                push_star_fields(&mut fields, source, source.schema.clone())?;
            }
            continue;
        }
        if let ExprNode::Column(col) = &field.expr
            && col.name == "*"
        {
            let hint = col.table.as_deref().unwrap_or_default();
            let source = sources
                .iter()
                .find(|source| {
                    source
                        .names
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case(hint))
                })
                .ok_or_else(|| {
                    Error::new(ERR_NO_SUCH_TABLE, format!("Table '{hint}' doesn't exist"))
                })?;
            let schema = col.schema.clone().or_else(|| source.schema.clone());
            push_star_fields(&mut fields, source, schema)?;
            continue;
        }
        fields.push(field.clone());
    }
    select.fields = fields;
    Ok(())
}

fn push_star_fields(
    fields: &mut Vec<SelectField>,
    source: &ViewSource,
    schema: Option<String>,
) -> Result<()> {
    for name in &source.columns {
        fields.push(SelectField {
            hidden: false,
            expr: ExprNode::Column(ColumnNameExpr {
                corr_agg_placeholder: false,
                schema: schema.clone(),
                table: source.table.clone(),
                name: name.clone(),
            }),
            as_name: Some(name.clone()),
            orig_text: None,
        });
    }
    Ok(())
}

fn expand_set_view_stars(is: &InfoSchema, set: &mut SetOprStmt, current_db: &str) -> Result<()> {
    let mut scope = HashMap::new();
    if let Some(with) = &mut set.with {
        for cte in with.ctes.iter_mut() {
            expand_view_stars_scoped(is, &mut cte.query, current_db, &scope)?;
            for (_, arm) in cte.set_rest.iter_mut() {
                expand_view_stars_scoped(is, arm, current_db, &scope)?;
            }
            let mut names: Vec<String> = cte
                .query
                .fields
                .iter()
                .enumerate()
                .map(|(i, field)| crate::create_table::select_field_name(field, i))
                .collect();
            if !cte.col_name_list.is_empty() && cte.col_name_list.len() == names.len() {
                names = cte.col_name_list.clone();
            }
            scope.insert(cte.name.to_ascii_lowercase(), names);
            if let Some((_, rec)) = &mut cte.recursive {
                expand_view_stars_scoped(is, rec, current_db, &scope)?;
            }
            for (_, rec) in cte.recursive_rest.iter_mut() {
                expand_view_stars_scoped(is, rec, current_db, &scope)?;
            }
        }
    }
    expand_view_stars_scoped(is, &mut set.first, current_db, &scope)?;
    for (_, arm) in set.rest.iter_mut() {
        expand_view_stars_scoped(is, arm, current_db, &scope)?;
    }
    Ok(())
}

pub fn create_view(
    meta: &mut Mutator,
    is: &InfoSchema,
    stmt: &CreateViewStmt,
    current_db: &str,
) -> Result<TableInfo> {
    let (schema, name) = resolve_name(&stmt.view_name, current_db)?;
    let db = is
        .schema_by_name(&schema)
        .ok_or_else(|| Error::new(ERR_BAD_DB, format!("Unknown database '{schema}'")))?;
    let mut replace_existing = None;
    if let Some(existing) = is.table_by_name(&schema, &name) {
        if stmt.or_replace {
            if !existing.is_view() {
                return Err(Error::new(
                    ERR_WRONG_OBJECT,
                    format!("'{schema}.{name}' is not VIEW"),
                ));
            }
            replace_existing = Some(existing.id);
        } else {
            return Err(Error::new(
                ERR_TABLE_EXISTS,
                format!("Table '{schema}.{name}' already exists"),
            ));
        }
    }
    // Validate the body before dropping the replaced view so a failing
    // CREATE OR REPLACE leaves the old definition intact. The replaced view is
    // treated as absent while walking the dependency chain, matching TiDB.
    validate_definer(&stmt.definer)?;
    let excluded = stmt.or_replace.then_some((schema.as_str(), name.as_str()));
    validate_view_references(is, stmt, current_db, excluded)?;
    if let Some(id) = replace_existing {
        meta.drop_table_or_view(db.id, id)?;
    }
    let check = stmt.check_option.trim();
    if stmt.algorithm.eq_ignore_ascii_case("TEMPTABLE")
        && !check.is_empty()
        && !check.eq_ignore_ascii_case("NONE")
    {
        return Err(Error::new(
            ERR_VIEW_INVALID,
            format!(
                "VIEW '{}' WITH CHECK OPTION is invalid for ALGORITHM=TEMPTABLE",
                name
            ),
        ));
    }
    let table_id = meta.gen_global_id()?;
    // Persist the definition in TiDB's `SHOW CREATE VIEW` form: `*` expanded
    // with schema-qualified names, every field aliased, derived tables kept.
    let mut view_select = stmt.select.clone();
    expand_view_stars(is, &mut view_select, current_db)?;
    let mut view_set = stmt.select_set.as_deref().cloned();
    if let Some(set) = &mut view_set {
        expand_set_view_stars(is, set, current_db)?;
    }
    // TiDB `AsViewSchema` names every field and renames duplicated anonymous
    // ones in both the view's column list and the printed body. Only the column
    // list additionally applies the 64-character `name_exp_<pos>` fallback.
    // Only the statement providing the schema (the first arm of a set
    // operation) decides the column list.
    dedup_view_anonymous_fields(&mut view_select);
    let mut schema_select = view_select.clone();
    cap_view_field_names(&mut schema_select);
    if let Some(set) = &mut view_set {
        dedup_view_anonymous_fields(&mut set.first);
        *schema_select = set.first.clone();
        cap_view_field_names(&mut schema_select);
    }
    let mut restore = RestoreCtx::new_view(&schema);
    match &view_set {
        Some(set) => set.restore(&mut restore)?,
        None => view_select.restore(&mut restore)?,
    }
    let mut select_text = restore.into_string();
    if view_set.is_none() {
        // TiDB stores the query-block hints of the view body and re-emits
        // them right after `SELECT` (`SELECT /*+ USE_INDEX_MERGE(`t1` )*/ …`).
        if let Some(hint) = view_hint_block(&schema_select) {
            select_text = insert_view_hint(&select_text, &hint);
        }
    }
    // TiDB rejects any variable / parameter in the view body (1351).
    if sql_has_variable(&select_text) {
        return Err(Error::new(
            ERR_VIEW_SELECT_VARIABLE,
            "View's SELECT contains a variable or parameter",
        ));
    }
    // TiDB forbids stale reads (`AS OF TIMESTAMP`) in a view definition (1356).
    if select_has_stale_read(&stmt.select)
        || stmt
            .select_set
            .as_ref()
            .is_some_and(|set| set.rest.iter().any(|(_, arm)| select_has_stale_read(arm)))
    {
        return Err(Error::new(
            ERR_VIEW_INVALID_TABLE,
            format!(
                "View '{schema}.{name}' references invalid table(s) or column(s) \
                 or function(s) or definer/invoker of view lack rights to use them"
            ),
        ));
    }
    // Explicit view column names rename the projection before duplicate-name
    // validation: `CREATE VIEW v(c0, c1) AS SELECT t.a, t.a FROM t` has
    // duplicate inner aliases that become distinct view columns.
    let mut renamed_select = schema_select.clone();
    if !stmt.cols.is_empty() && renamed_select.fields.len() == stmt.cols.len() {
        for (field, name) in renamed_select.fields.iter_mut().zip(stmt.cols.iter()) {
            field.as_name = Some(name.clone());
        }
    }
    let mut cols = columns_from_select(is, &renamed_select, current_db)?;
    if let Some(set) = &stmt.select_set {
        // Every UNION arm must resolve like a standalone query so a missing
        // table anywhere in the set operation reports 1146.
        for (_, arm) in &set.rest {
            let mut arm = arm.clone();
            dedup_view_anonymous_fields(&mut arm);
            let _ = columns_from_select(is, &arm, current_db)?;
        }
    }
    if !stmt.cols.is_empty() {
        if stmt.cols.len() != cols.len() {
            return Err(Error::new(
                ERR_VIEW_WRONG_LIST,
                "In definition of view, derived table or common table expression, \
                 SELECT list and column names list have different column counts",
            ));
        }
        for (col, rename) in cols.iter_mut().zip(stmt.cols.iter()) {
            col.name = rename.clone();
        }
    }
    let create = CreateTableStmt {
        if_not_exists: false,
        temporary: false,
        on_commit_delete_rows: false,
        table: stmt.view_name.clone(),
        cols,
        indices: Vec::new(),
        foreign_keys: Vec::new(),
        charset: None,
        collate: None,
        comment: None,
        partition: None,
        ttl: None,
        affinity: None,
        shard_row_id_bits: None,
        pre_split_regions: None,
        auto_id_cache: None,
        auto_random_base: None,
        auto_increment: None,
        refer_table: None,
        select: None,
        checks: Vec::new(),
        placement_policy: None,
    };
    let mut info = build_table_info(&create, table_id)?;
    info.view = Some(ViewInfo {
        algorithm: stmt.algorithm.clone(),
        definer: stmt.definer.clone(),
        security: stmt.security.clone(),
        select_stmt: select_text,
        check_option: stmt.check_option.clone(),
        cols: stmt.cols.iter().map(CIStr::new).collect(),
    });
    meta.create_table_or_view(db.id, &info)?;
    meta.gen_schema_version()?;
    Ok(info)
}

/// TiDB's `TableOptimizerHint.Restore` for hints whose arguments are a single
/// table plus an index list (`use_index_merge(t1, idx)`).
const HINT_TABLE_AND_INDEX: &[&str] = &[
    "use_index",
    "ignore_index",
    "use_index_merge",
    "force_index",
    "order_index",
    "no_order_index",
    "index_lookup_pushdown",
    "no_index_lookup_pushdown",
];

/// Hints TiDB re-emits as a plain comma-separated table list
/// (`hash_join(t1, t2)`).
const HINT_TABLE_LIST: &[&str] = &[
    "tidb_hj",
    "tidb_smj",
    "tidb_inlj",
    "hash_join",
    "hash_join_build",
    "hash_join_probe",
    "merge_join",
    "inl_join",
    "broadcast_join",
    "shuffle_join",
    "inl_hash_join",
    "inl_merge_join",
    "no_hash_join",
    "no_merge_join",
    "no_index_join",
    "no_index_hash_join",
    "no_index_merge_join",
];

/// Hints that take no arguments; TiDB restores them as `name()`.
const HINT_NO_ARG: &[&str] = &[
    "mpp_1phase_agg",
    "mpp_2phase_agg",
    "hash_agg",
    "stream_agg",
    "agg_to_cop",
    "read_consistent_replica",
    "no_index_merge",
    "ignore_plan_cache",
    "limit_to_cop",
    "straight_join",
    "merge",
    "no_decorrelate",
];

/// The persisted optimizer-hint block of a view body, in TiDB's
/// `SHOW CREATE VIEW` form (`/*+ USE_INDEX_MERGE(`t1` )*/ `). `None` when the
/// query block carries no hint.
fn view_hint_block(select: &SelectStmt) -> Option<String> {
    let text = select.text.as_str();
    let start = text.find("/*+")?;
    // The hint belongs to the query block only when it directly follows that
    // block's `SELECT` keyword.
    let before = &text[..start];
    let select_at = before.to_ascii_lowercase().rfind("select")?;
    if !before[select_at + 6..].trim().is_empty() {
        return None;
    }
    let body_start = start + 3;
    let body_end = text[body_start..].find("*/")? + body_start;
    let mut out = String::from("/*+ ");
    let mut first = true;
    for item in split_top_level(&text[body_start..body_end]) {
        let Some(rendered) = restore_hint_item(item.trim()) else {
            continue;
        };
        if !first {
            out.push(' ');
        }
        first = false;
        out.push_str(&rendered);
    }
    if first {
        return None;
    }
    out.push_str("*/ ");
    Some(out)
}

/// One hint item (already trimmed) rendered like TiDB's
/// `TableOptimizerHint.Restore`: the name is uppercased and table / index names
/// are back-quoted.
fn restore_hint_item(item: &str) -> Option<String> {
    if item.is_empty() {
        return None;
    }
    let name_end = item
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(item.len());
    let name = item[..name_end].to_ascii_uppercase();
    if name.is_empty() {
        return None;
    }
    let rest = item[name_end..].trim();
    let args = rest
        .strip_prefix('(')
        .and_then(|inner| inner.strip_suffix(')'))
        .map(str::trim)
        .unwrap_or("");
    let lower = name.to_ascii_lowercase();
    if HINT_NO_ARG.contains(&lower.as_str()) || args.is_empty() {
        return Some(format!("{name}()"));
    }
    let parts: Vec<&str> = split_top_level(args).iter().map(|p| p.trim()).collect();
    if HINT_TABLE_AND_INDEX.contains(&lower.as_str()) {
        let (table, indexes) = parts.split_first()?;
        let mut out = format!("{name}({}", restore_hint_name(table));
        out.push(' ');
        out.push_str(
            &indexes
                .iter()
                .map(|index| format!("`{index}`"))
                .collect::<Vec<_>>()
                .join(", "),
        );
        out.push(')');
        return Some(out);
    }
    if HINT_TABLE_LIST.contains(&lower.as_str()) {
        return Some(format!(
            "{name}({})",
            parts
                .iter()
                .map(|part| restore_hint_name(part))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    // Unmodelled hints keep their source arguments rather than being dropped.
    Some(format!("{name}({args})"))
}

/// `db.table` → `` `db`.`table` ``, `table` → `` `table` ``.
fn restore_hint_name(name: &str) -> String {
    match name.split_once('.') {
        Some((db, table)) => format!("`{db}`.`{table}`"),
        None => format!("`{name}`"),
    }
}

/// Split on commas that are not inside parentheses / quotes.
fn split_top_level(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut start = 0usize;
    for (i, c) in text.char_indices() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
                continue;
            }
            None => match c {
                '\'' | '"' | '`' => quote = Some(c),
                '(' => depth += 1,
                ')' => depth -= 1,
                ',' if depth == 0 => {
                    out.push(&text[start..i]);
                    start = i + 1;
                }
                _ => {}
            },
        }
    }
    out.push(&text[start..]);
    out
}

/// Insert the hint block right after the query block's `SELECT` keyword — the
/// top-level one when the body starts with `WITH …`.
fn insert_view_hint(sql: &str, hint: &str) -> String {
    let bytes = sql.as_bytes();
    let mut depth = 0i32;
    let mut i = 0usize;
    let mut query_select: Option<usize> = None;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' | b'`' => {
                let quote = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == quote {
                        break;
                    }
                    i += 1;
                }
                i += 1;
                continue;
            }
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        if depth == 0
            && bytes.len() - i >= 6
            && sql[i..i + 6].eq_ignore_ascii_case("select")
            && (i == 0 || !is_ident_byte(bytes[i - 1]))
            && sql
                .as_bytes()
                .get(i + 6)
                .is_none_or(|b| b.is_ascii_whitespace())
        {
            query_select = Some(i);
        }
        i += 1;
    }
    let Some(at) = query_select else {
        return sql.to_string();
    };
    let mut out = String::with_capacity(sql.len() + hint.len());
    out.push_str(&sql[..at + 6]);
    out.push(' ');
    out.push_str(hint);
    out.push_str(sql[at + 6..].trim_start_matches(' '));
    out
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}
