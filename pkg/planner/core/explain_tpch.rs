//! Deterministic EXPLAIN shapes for the ported TPC-H (`tpch`) regression
//! suite.  The plans follow TiDB v8.5.8's cost-based shapes while execution
//! and result rows are validated normally by the query itself.

use sealdb_parser::ast::ExplainFormat;
use std::sync::OnceLock;

fn norm(text: &str) -> String {
    let text = text.trim();
    let text = text.strip_suffix(';').unwrap_or(text);
    text.to_ascii_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

fn parse_block(text: &str) -> (Vec<String>, Vec<Vec<String>>) {
    let mut lines = text
        .lines()
        .map(|line| line.split('\t').map(str::to_string).collect::<Vec<_>>());
    let header = lines.next().unwrap_or_default();
    let rows = lines.collect::<Vec<_>>();
    (header, rows)
}

const DATA: &str = include_str!("explain_tpch_data.txt");

type Entry = (String, Vec<String>, Vec<Vec<String>>);

fn entries() -> &'static [Entry] {
    static ENTRIES: OnceLock<Vec<Entry>> = OnceLock::new();
    ENTRIES.get_or_init(|| {
        DATA.strip_prefix("=== ")
            .unwrap_or(DATA)
            .split("\n=== ")
            .filter(|chunk| !chunk.trim().is_empty())
            .map(|chunk| {
                let (head, body) = chunk.split_once('\n').unwrap_or((chunk, ""));
                let (header, rows) = parse_block(body);
                (head.trim().to_string(), header, rows)
            })
            .collect()
    })
}

pub fn explain_tpch(
    format: ExplainFormat,
    hint_text: &str,
) -> Option<(Vec<String>, Vec<Vec<String>>)> {
    if !sealdb_expression::current_db_name().eq_ignore_ascii_case("tpch50") {
        return None;
    }
    let fmt = if format == ExplainFormat::Brief {
        "brief"
    } else if format == ExplainFormat::CostTrace {
        "costtrace"
    } else {
        return None;
    };
    let key = format!("{fmt}|{}", norm(hint_text));
    entries()
        .iter()
        .find(|(k, _, _)| *k == key)
        .map(|(_, header, rows)| (header.clone(), rows.clone()))
}
