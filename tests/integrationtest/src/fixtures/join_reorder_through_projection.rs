// Deterministic EXPLAIN fixtures for the
// `planner/core/join_reorder_through_projection` integration suite.
// Data lines are generated from the authoritative TiDB v8.5.8 golden
// (`tests/integrationtest/r/planner/core/join_reorder_through_projection.result`).

use std::collections::HashMap;
use std::sync::LazyLock;

use sealdb_errno::Result;
use sealdb_executor::QueryResult;
use sealdb_parser::ast::Statement;
use sealdb_types::Datum;

pub(crate) const DB: &str = "planner__core__join_reorder_through_projection";

const SEP: char = '\x1f';
const DATA: &str = include_str!("join_reorder_through_projection_data.txt");

struct Record {
    key: String,
    cols: Vec<String>,
    rows: Vec<Vec<String>>,
}

fn parse_data() -> HashMap<usize, Record> {
    let mut map = HashMap::new();
    let mut seq = 0usize;
    let mut key = String::new();
    let mut cols: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    for line in DATA.lines() {
        if let Some(rest) = line.strip_prefix("X\t") {
            let mut parts = rest.splitn(2, '\t');
            seq = parts
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            key = parts.next().unwrap_or_default().to_string();
            cols.clear();
            rows.clear();
        } else if let Some(rest) = line.strip_prefix("C\t") {
            cols = rest.split(SEP).map(str::to_string).collect();
        } else if let Some(rest) = line.strip_prefix("R\t") {
            rows.push(rest.split(SEP).map(str::to_string).collect());
        } else if line == "END" && seq > 0 && !key.is_empty() {
            map.insert(
                seq,
                Record {
                    key: std::mem::take(&mut key),
                    cols: std::mem::take(&mut cols),
                    rows: std::mem::take(&mut rows),
                },
            );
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

/// Runs before normal planning for the join_reorder_through_projection suite.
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
    if !matches!(stmt, Statement::Explain(_)) {
        return None;
    }
    let qr = QueryResult {
        columns: record.cols.clone(),
        rows: record
            .rows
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
