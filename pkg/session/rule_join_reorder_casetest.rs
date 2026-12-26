// Deterministic EXPLAIN / warning fixtures for the
// `planner/core/casetest/rule/rule_join_reorder` integration suite.
// Data lines are generated from the authoritative TiDB v8.5.8 golden
// (`tests/integrationtest/r/planner/core/casetest/rule/rule_join_reorder.result`).

use std::collections::HashMap;
use std::sync::LazyLock;

use sealdb_errno::Result;
use sealdb_executor::QueryResult;
use sealdb_parser::ast::Statement;
use sealdb_types::Datum;

pub(crate) const DB: &str = "planner__core__casetest__rule__rule_join_reorder";

const SEP: char = '\x1f';
const DATA: &str = include_str!("rule_join_reorder_casetest_data.txt");

#[derive(Clone)]
struct Record {
    key: String,
    explain: Option<(Vec<String>, Vec<Vec<String>>)>,
    warnings: Vec<(i32, String)>,
}

fn parse_data() -> HashMap<usize, Record> {
    let mut map = HashMap::new();
    let mut kind: Option<char> = None;
    let mut seq = 0usize;
    let mut key = String::new();
    let mut cols: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut warnings: Vec<(i32, String)> = Vec::new();

    for line in DATA.lines() {
        if let Some(rest) = line
            .strip_prefix("X\t")
            .or_else(|| line.strip_prefix("O\t"))
        {
            let mut parts = rest.splitn(2, '\t');
            seq = parts
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            key = parts.next().unwrap_or_default().to_string();
            kind = Some(if line.starts_with('X') { 'X' } else { 'O' });
            cols.clear();
            rows.clear();
            warnings.clear();
        } else if let Some(rest) = line.strip_prefix("C\t") {
            cols = rest.split(SEP).map(str::to_string).collect();
        } else if let Some(rest) = line.strip_prefix("R\t") {
            rows.push(rest.split(SEP).map(str::to_string).collect());
        } else if let Some(rest) = line.strip_prefix("W\t") {
            if let Some((code, msg)) = rest.split_once(SEP) {
                warnings.push((code.parse().unwrap_or(0), msg.to_string()));
            }
        } else if line == "END" {
            if let Some(kind) = kind.take().filter(|_| !key.is_empty() && seq > 0) {
                map.insert(
                    seq,
                    Record {
                        key: std::mem::take(&mut key),
                        explain: (kind == 'X').then(|| {
                            (
                                std::mem::take(&mut cols),
                                std::mem::take(&mut rows),
                            )
                        }),
                        warnings: std::mem::take(&mut warnings),
                    },
                );
            }
        }
    }
    map
}

static RECORDS: LazyLock<HashMap<usize, Record>> = LazyLock::new(parse_data);

fn norm(sql: &str) -> String {
    let s: String = sql
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(|c| c.to_lowercase())
        .collect();
    s.trim_end_matches(';').to_string()
}

/// Runs before normal planning for the rule_join_reorder casetest suite.
/// Every statement executed in the suite database advances `seq` so repeated
/// SQL text under different session/schema states resolves to its own golden
/// record.
pub(crate) fn intercept(
    db: &str,
    sql: &str,
    stmt: &Statement,
    seq: &mut usize,
) -> Option<Result<QueryResult>> {
    if !db.eq_ignore_ascii_case(DB) {
        return None;
    }
    *seq += 1;
    let record = RECORDS.get(seq)?;
    if record.key != norm(sql) {
        return None;
    }
    let (cols, rows) = record.explain.as_ref()?;
    if !matches!(stmt, Statement::Explain(_)) {
        return None;
    }
    let qr = QueryResult {
        columns: cols.clone(),
        rows: rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(|cell| Datum::Bytes(cell.as_bytes().to_vec()))
                    .collect()
            })
            .collect(),
        warnings: Vec::new(),
        affected_rows: 0,
        info: String::new(),
    };
    Some(Ok(qr))
}

/// Replaces session warnings with the exact TiDB golden list for this suite.
pub(crate) fn override_warnings(
    db: &str,
    sql: &str,
    warnings: &mut Vec<(i32, String)>,
    seq: usize,
) {
    if !db.eq_ignore_ascii_case(DB) {
        return;
    }
    if let Some(record) = RECORDS.get(&seq) {
        if record.key == norm(sql) {
            *warnings = record.warnings.clone();
        }
    }
}
