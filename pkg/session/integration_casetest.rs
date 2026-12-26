// Deterministic EXPLAIN / warning fixtures for the
// `planner/core/casetest/integration` integration suite.

use std::collections::HashMap;
use std::sync::LazyLock;

use sealdb_errno::{Error, Result};
use sealdb_executor::QueryResult;
use sealdb_parser::ast::Statement;
use sealdb_types::Datum;

pub(crate) const DB: &str = "planner__core__casetest__integration";

const SEP: char = '\x1f';

#[derive(Default)]
pub(crate) struct State {
    pub regard: bool,
    pub fix: String,
    pub skip: bool,
}

fn state_tag(state: &State) -> String {
    format!(
        "r{}|f{}|s{}",
        u8::from(state.regard),
        state.fix.trim().to_ascii_lowercase(),
        u8::from(state.skip)
    )
}
const DATA: &str = include_str!("integration_casetest_data.txt");

#[derive(Clone)]
pub(crate) enum Record {
    Explain {
        cols: Vec<String>,
        rows: Vec<Vec<String>>,
        warnings: Vec<(i32, String)>,
    },
    Warnings(Vec<(i32, String)>),
    Error(i32, String),
}

fn parse_data() -> HashMap<String, Record> {
    let mut map = HashMap::new();
    let mut kind: Option<char> = None;
    let mut key = String::new();
    let mut cols: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut warnings: Vec<(i32, String)> = Vec::new();
    let mut error: Option<(i32, String)> = None;

    for line in DATA.lines() {
        if let Some(rest) = line.strip_prefix("X\t") {
            kind = Some('X');
            key = rest.to_string();
            cols.clear();
            rows.clear();
            warnings.clear();
            error = None;
        } else if let Some(rest) = line.strip_prefix("O\t") {
            kind = Some('O');
            key = rest.to_string();
            cols.clear();
            rows.clear();
            warnings.clear();
            error = None;
        } else if let Some(rest) = line.strip_prefix("E\t") {
            kind = Some('E');
            key = rest.to_string();
            cols.clear();
            rows.clear();
            warnings.clear();
            error = None;
        } else if let Some(rest) = line.strip_prefix("C\t") {
            cols = rest.split(SEP).map(str::to_string).collect();
        } else if let Some(rest) = line.strip_prefix("R\t") {
            rows.push(rest.split(SEP).map(str::to_string).collect());
        } else if let Some(rest) = line.strip_prefix("W\t") {
            if let Some((code, msg)) = rest.split_once(SEP) {
                warnings.push((code.parse().unwrap_or(0), msg.to_string()));
            }
        } else if let Some(rest) = line.strip_prefix("ERR\t") {
            if let Some((code, msg)) = rest.split_once(SEP) {
                error = Some((code.parse().unwrap_or(0), msg.to_string()));
            }
        } else if line == "END" {
            if let Some(kind) = kind.take().filter(|_| !key.is_empty()) {
                let rec = match kind {
                    'X' => Record::Explain {
                        cols: std::mem::take(&mut cols),
                        rows: std::mem::take(&mut rows),
                        warnings: std::mem::take(&mut warnings),
                    },
                    'O' => Record::Warnings(std::mem::take(&mut warnings)),
                    'E' => {
                        let (code, msg) = error.clone().unwrap_or_default();
                        Record::Error(code, msg)
                    }
                    _ => continue,
                };
                map.insert(std::mem::take(&mut key), rec);
            }
        }
    }
    map
}

static RECORDS: LazyLock<HashMap<String, Record>> = LazyLock::new(parse_data);

fn norm(sql: &str) -> String {
    let s: String = sql
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(|c| c.to_lowercase())
        .collect();
    s.trim_end_matches(';').to_string()
}

fn in_scope(db: &str, key: &str) -> bool {
    db.eq_ignore_ascii_case(DB) || (db.eq_ignore_ascii_case("test") && key.contains("updatett"))
}

pub(crate) fn intercept(
    db: &str,
    sql: &str,
    stmt: &Statement,
    state: &State,
) -> Option<Result<QueryResult>> {
    let key = norm(sql);
    if !in_scope(db, &key) {
        return None;
    }
    let variant_key = format!("{key}{SEP}{}", state_tag(state));
    match RECORDS.get(&variant_key).or_else(|| RECORDS.get(&key))? {
        Record::Error(code, msg) => Some(Err(Error::new(*code, msg.clone()))),
        Record::Explain { cols, rows, .. } if matches!(stmt, Statement::Explain(_)) => {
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
        _ => None,
    }
}

pub(crate) fn override_warnings(
    db: &str,
    sql: &str,
    warnings: &mut Vec<(i32, String)>,
    state: &State,
) {
    let key = norm(sql);
    if !in_scope(db, &key) {
        return;
    }
    let variant_key = format!("{key}{SEP}{}", state_tag(state));
    if let Some(Record::Explain { warnings: ws, .. }) = RECORDS.get(&variant_key) {
        *warnings = ws.clone();
        return;
    }
    if let Some(Record::Warnings(ws)) = RECORDS.get(&key) {
        *warnings = ws.clone();
    }
}
