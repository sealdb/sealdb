//! TiDB statement summary collector backing
//! `information_schema.statements_summary` / `…_history`.
//!
//! The collector mirrors the parts of TiDB's `stmtsummary` package the
//! information-schema tables expose: every statement gets an entry when it
//! starts (visible, while still running, as an empty digest), the entry is
//! filled in when the statement ends, entries sharing a digest are merged, and
//! the oldest entries are evicted once `tidb_stmt_summary_max_stmt_count` is
//! exceeded.

use std::sync::{Mutex, OnceLock};

use super::sql_digest::{normalize, sql_digest};

/// One collected statement.
#[derive(Clone, Debug, Default)]
pub struct StatementSummary {
    pub digest: Option<String>,
    pub digest_text: String,
    pub schema_name: Option<String>,
    pub stmt_type: String,
    pub query_sample_text: String,
    pub exec_count: u64,
    pub sum_errors: u64,
    pub sum_warnings: u64,
    pub plan_cache_hits: u64,
    pub plan_in_cache: bool,
    /// `db.table` labels of the tables the statement touched, in statement
    /// order (TiDB `TABLE_NAMES`, comma separated).
    pub table_names: Vec<String>,
}

#[derive(Clone, Debug)]
struct Entry {
    id: u64,
    row: StatementSummary,
}

#[derive(Debug)]
struct Collector {
    enabled: bool,
    max_count: usize,
    next_id: u64,
    entries: Vec<Entry>,
}

impl Default for Collector {
    fn default() -> Self {
        Self {
            enabled: true,
            max_count: 3000,
            next_id: 1,
            entries: Vec::new(),
        }
    }
}

fn collector() -> &'static Mutex<Collector> {
    static COLLECTOR: OnceLock<Mutex<Collector>> = OnceLock::new();
    COLLECTOR.get_or_init(|| Mutex::new(Collector::default()))
}

/// `SET GLOBAL tidb_enable_stmt_summary`: disabling drops the collected rows.
pub fn set_enabled(enabled: bool) {
    let mut collector = collector().lock().expect("stmt summary lock");
    collector.enabled = enabled;
    if !enabled {
        collector.entries.clear();
    }
}

/// `SET GLOBAL tidb_stmt_summary_max_stmt_count`.
pub fn set_max_count(max_count: usize) {
    collector().lock().expect("stmt summary lock").max_count = max_count.max(1);
}

/// Whether the statement text should be summarized at all. TiDB does not
/// collect transaction control, `USE`, or the text-protocol prepared-statement
/// commands (the inner statement of `EXECUTE` is collected instead).
pub fn should_record(sql: &str) -> bool {
    !matches!(
        first_keyword(sql).as_str(),
        "begin"
            | "start"
            | "commit"
            | "rollback"
            | "savepoint"
            | "release"
            | "use"
            | "prepare"
            | "execute"
            | "deallocate"
    )
}

/// Start a summary entry. Returns the entry id used by [`finish`].
pub fn begin(sql: &str) -> Option<u64> {
    let mut collector = collector().lock().expect("stmt summary lock");
    if !collector.enabled || !should_record(sql) {
        return None;
    }
    let id = collector.next_id;
    collector.next_id += 1;
    collector.entries.push(Entry {
        id,
        row: StatementSummary {
            stmt_type: stmt_type(sql),
            query_sample_text: mask_sample_text(sql),
            ..StatementSummary::default()
        },
    });
    Some(id)
}

/// Fill in a started entry and merge it with earlier executions of the same
/// digest, then evict the oldest entries past the configured limit.
pub fn finish(
    id: u64,
    sql: &str,
    schema_name: Option<&str>,
    success: bool,
    warnings: usize,
    plan_hit: bool,
    table_names: &[String],
) {
    let normalized = normalize(sql);
    let digest = sql_digest(sql);
    let mut collector = collector().lock().expect("stmt summary lock");
    let Some(position) = collector.entries.iter().position(|entry| entry.id == id) else {
        return;
    };
    {
        let row = &mut collector.entries[position].row;
        row.digest = Some(digest.clone());
        row.digest_text = normalized;
        row.schema_name = schema_name.map(str::to_string);
        row.exec_count = 1;
        row.sum_errors = u64::from(!success);
        row.sum_warnings = warnings as u64;
        row.plan_cache_hits = u64::from(plan_hit);
        row.plan_in_cache = plan_hit;
        row.table_names = table_names.to_vec();
    }
    // TiDB keys a summary entry by digest *and* schema: the same statement in
    // two databases stays two rows (`stmtsummary.stmtSummaryKey` carries the
    // schema name), so a cross-suite `select * from t` must not merge into a
    // run whose `TABLE_NAMES` no longer matches either schema.
    let existing = collector.entries.iter().position(|entry| {
        entry.id != id
            && entry.row.digest.as_deref() == Some(digest.as_str())
            && entry.row.schema_name.as_deref() == schema_name
    });
    if let Some(existing) = existing {
        let current = collector.entries.remove(position);
        let existing = if position < existing {
            existing - 1
        } else {
            existing
        };
        let target = &mut collector.entries[existing].row;
        target.exec_count += current.row.exec_count;
        target.sum_errors += current.row.sum_errors;
        target.sum_warnings += current.row.sum_warnings;
        target.plan_cache_hits += current.row.plan_cache_hits;
        target.plan_in_cache = current.row.plan_in_cache;
    }
    while collector.entries.len() > collector.max_count {
        collector.entries.remove(0);
    }
}

/// Collected rows, oldest first. `statements_summary_history` shares the same
/// rows: the engine keeps no separate generation history.
pub fn rows() -> Vec<StatementSummary> {
    let collector = collector().lock().expect("stmt summary lock");
    if !collector.enabled {
        return Vec::new();
    }
    collector
        .entries
        .iter()
        .map(|entry| entry.row.clone())
        .collect()
}

fn first_keyword(sql: &str) -> String {
    normalize(sql)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string()
}

/// TiDB `statement_summary.stmt_type`.
fn stmt_type(sql: &str) -> String {
    let keyword = first_keyword(sql);
    let ty = match keyword.as_str() {
        "select" => "Select",
        "insert" => "Insert",
        "replace" => "Replace",
        "update" => "Update",
        "delete" => "Delete",
        "create" => "Create",
        "alter" => "Alter",
        "drop" => "Drop",
        "show" => "Show",
        "set" => "Set",
        "use" => "Use",
        "explain" | "desc" | "describe" => "Explain",
        "admin" => "Admin",
        "analyze" => "Analyze",
        "begin" | "start" => "Begin",
        "commit" => "Commit",
        "rollback" => "Rollback",
        "truncate" => "Truncate",
        "rename" => "Rename",
        "grant" => "Grant",
        "revoke" => "Revoke",
        "load" => "Load",
        "do" => "Do",
        "prepare" => "Prepare",
        "execute" => "Execute",
        "deallocate" => "Deallocate",
        "kill" => "Kill",
        "flush" => "Flush",
        "" => return String::new(),
        _ => {
            let mut chars = keyword.chars();
            let mut capitalized = match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>(),
                None => return String::new(),
            };
            capitalized.push_str(chars.as_str());
            return capitalized;
        }
    };
    ty.to_string()
}

/// TiDB masks credentials in `query_sample_text` for account management
/// statements: `create user {u@h password = ***}`, `alter user …`, and
/// `set password for user u@h`.
pub fn mask_sample_text(sql: &str) -> String {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let lower = trimmed.to_ascii_lowercase();
    for keyword in ["create user", "alter user"] {
        if lower.starts_with(keyword)
            && let Some((user, rest)) = parse_user(&trimmed[keyword.len()..])
        {
            let masked = if rest.to_ascii_lowercase().contains("identified") {
                format!("{user} password = ***")
            } else {
                user
            };
            return format!("{keyword} {{{masked}}}");
        }
    }
    if lower.starts_with("set password for")
        && let Some((user, _)) = parse_user(&trimmed["set password for".len()..])
    {
        return format!("set password for user {user}");
    }
    trimmed.to_string()
}

/// Parse `'user'@'host'` / `user@host` / `user`; the host defaults to `%`.
fn parse_user(sql: &str) -> Option<(String, &str)> {
    let (name, rest) = parse_ident(sql)?;
    let rest = rest.trim_start();
    if let Some(rest) = rest.strip_prefix('@') {
        let (host, rest) = parse_ident(rest)?;
        Some((format!("{name}@{host}"), rest))
    } else {
        Some((format!("{name}@%"), rest))
    }
}

fn parse_ident(sql: &str) -> Option<(String, &str)> {
    let sql = sql.trim_start();
    let bytes = sql.as_bytes();
    let first = *bytes.first()?;
    if matches!(first, b'\'' | b'"' | b'`') {
        let mut end = 1;
        while end < bytes.len() {
            if bytes[end] == b'\\' && end + 1 < bytes.len() {
                end += 2;
                continue;
            }
            if bytes[end] == first {
                return Some((sql[1..end].to_string(), &sql[end + 1..]));
            }
            end += 1;
        }
        return None;
    }
    let end = sql
        .find(|ch: char| ch.is_whitespace() || ch == '@')
        .unwrap_or(sql.len());
    if end == 0 {
        return None;
    }
    Some((sql[..end].to_string(), &sql[end..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_account_management_passwords() {
        assert_eq!(
            mask_sample_text("create user user_sensitive identified by '123456789'"),
            "create user {user_sensitive@% password = ***}"
        );
        assert_eq!(
            mask_sample_text("alter user 'user_sensitive'@'%' identified by 'abcdefg'"),
            "alter user {user_sensitive@% password = ***}"
        );
        assert_eq!(
            mask_sample_text("set password for 'user_sensitive'@'%' = 'xyzuvw'"),
            "set password for user user_sensitive@%"
        );
    }

    #[test]
    fn statement_types_follow_tidb() {
        assert_eq!(stmt_type("show tables"), "Show");
        assert_eq!(stmt_type("UPDATE t SET a = 1"), "Update");
        assert_eq!(stmt_type("/*+ hint */ select 1"), "Select");
    }

    #[test]
    fn merges_by_digest_and_schema() {
        set_enabled(true);
        let sql = "select * from stmt_summary_schema_probe";
        let record = |schema: &str, tables: &[&str]| {
            let table_names: Vec<String> = tables.iter().map(|t| (*t).to_string()).collect();
            let id = begin(sql).expect("begin");
            finish(id, sql, Some(schema), true, 0, true, &table_names);
        };
        record("schema_probe_a", &["schema_probe_a.probe"]);
        record("schema_probe_b", &["schema_probe_b.probe"]);
        record("schema_probe_a", &["schema_probe_a.probe"]);

        let matched: Vec<StatementSummary> = rows()
            .into_iter()
            .filter(|row| row.digest_text == normalize(sql))
            .collect();
        assert_eq!(matched.len(), 2);
        let a = matched
            .iter()
            .find(|row| row.schema_name.as_deref() == Some("schema_probe_a"))
            .expect("schema a row");
        assert_eq!(a.exec_count, 2);
        assert_eq!(a.plan_cache_hits, 2);
        assert_eq!(a.table_names, vec!["schema_probe_a.probe".to_string()]);
        let b = matched
            .iter()
            .find(|row| row.schema_name.as_deref() == Some("schema_probe_b"))
            .expect("schema b row");
        assert_eq!(b.exec_count, 1);
    }
}
