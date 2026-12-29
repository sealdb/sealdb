/// SQL text helpers for the MySQL text and prepared-statement protocols.
///
/// The server layer needs to split multi-statement payloads and bind `?`
/// parameters without breaking semicolons/question marks inside string
/// literals, quoted identifiers or comments. TiDB delegates both to its real
/// lexer/parser; here a small MySQL-aware scanner covers the same token
/// boundaries and renders typed `Datum` values as SQL literals.
use crate::ast::expressions::ValueExpr;
use crate::format::RestoreCtx;
use sealdb_errno::{ERR_WRONG_ARGUMENTS, Error, Result};
use sealdb_types::Datum;

/// Split a COM_QUERY payload on top-level semicolons, ignoring semicolons in
/// string literals, quoted identifiers and comments. Empty statements are
/// dropped, matching how clients send a trailing `;`.
pub fn split_statements(sql: &str) -> Vec<String> {
    let (_, semicolons) = special_positions(sql);
    let mut out = Vec::new();
    let mut start = 0usize;
    for pos in semicolons {
        push_statement(&mut out, &sql[start..pos]);
        start = pos + 1;
    }
    push_statement(&mut out, &sql[start..]);
    out
}

/// First top-level statement of `sql` (or the whole payload when there is no
/// top-level semicolon).
pub fn first_statement(sql: &str) -> String {
    split_statements(sql)
        .into_iter()
        .next()
        .unwrap_or_else(|| sql.to_string())
}

fn push_statement(out: &mut Vec<String>, text: &str) {
    if !text.trim().is_empty() {
        out.push(text.to_string());
    }
}

/// Number of `?` parameter placeholders outside literals and comments.
pub fn count_placeholders(sql: &str) -> usize {
    special_positions(sql).0.len()
}

/// Bind binary-protocol `?` placeholders to typed `Datum` values. Every
/// `Datum` variant renders as a valid SQL literal (quoted text with MySQL
/// escaping, `X'…'` for binary values, typed decimal/time/bool forms).
pub fn bind_placeholders(sql: &str, params: &[Datum]) -> Result<String> {
    let (placeholders, _) = special_positions(sql);
    if placeholders.len() != params.len() {
        return Err(Error::new(
            ERR_WRONG_ARGUMENTS,
            format!(
                "Incorrect arguments to mysqld_stmt_execute: expected {} parameters, got {}",
                placeholders.len(),
                params.len()
            ),
        ));
    }
    let mut out = String::with_capacity(sql.len() + params.len() * 8);
    let mut last = 0usize;
    for (pos, value) in placeholders.iter().zip(params) {
        out.push_str(&sql[last..*pos]);
        out.push_str(&datum_sql_literal(value)?);
        last = pos + 1;
    }
    out.push_str(&sql[last..]);
    Ok(out)
}

/// Render a `Datum` as a SQL literal usable in a prepared statement template.
pub fn datum_sql_literal(value: &Datum) -> Result<String> {
    match value {
        Datum::Bytes(bytes) => {
            // Text parameters stay string literals; bytes that are not valid
            // UTF-8 (or contain NUL) must stay binary via a hex literal so they
            // are not mangled by lossy conversion.
            if let Ok(text) = std::str::from_utf8(bytes)
                && !bytes.contains(&0)
            {
                let mut ctx = RestoreCtx::new();
                ValueExpr {
                    datum: Datum::Bytes(text.as_bytes().to_vec()),
                }
                .restore(&mut ctx)?;
                Ok(ctx.into_string())
            } else {
                Ok(hex_literal(bytes))
            }
        }
        Datum::Bit(bytes) => Ok(hex_literal(bytes)),
        other => {
            let mut ctx = RestoreCtx::new();
            ValueExpr {
                datum: other.clone(),
            }
            .restore(&mut ctx)?;
            Ok(ctx.into_string())
        }
    }
}

fn hex_literal(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2 + 3);
    out.push_str("X'");
    for byte in bytes {
        out.push_str(&format!("{byte:02X}"));
    }
    out.push('\'');
    out
}

/// Byte offsets of top-level `?` placeholders and `;` separators.
fn special_positions(sql: &str) -> (Vec<usize>, Vec<usize>) {
    let bytes = sql.as_bytes();
    let n = bytes.len();
    let mut placeholders = Vec::new();
    let mut semicolons = Vec::new();
    let mut i = 0usize;
    while i < n {
        match bytes[i] {
            b'\'' | b'"' | b'`' => {
                i = skip_quoted(sql, i);
            }
            b'#' => {
                i = skip_line_comment(sql, i + 1);
            }
            b'-' if i + 1 < n && bytes[i + 1] == b'-' => {
                // MySQL treats `--` as a comment only when followed by
                // whitespace/control (or end of input); `a--b` is subtraction.
                let is_comment =
                    i + 2 >= n || bytes[i + 2].is_ascii_whitespace() || bytes[i + 2] < 0x20;
                if is_comment {
                    i = skip_line_comment(sql, i + 2);
                } else {
                    i += 1;
                }
            }
            b'/' if i + 1 < n && bytes[i + 1] == b'*' => {
                i = skip_block_comment(sql, i + 2);
            }
            b'?' => {
                placeholders.push(i);
                i += 1;
            }
            b';' => {
                semicolons.push(i);
                i += 1;
            }
            _ => i += char_len(sql, i),
        }
    }
    (placeholders, semicolons)
}

fn skip_line_comment(sql: &str, mut i: usize) -> usize {
    let bytes = sql.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            return i + 1;
        }
        i += char_len(sql, i);
    }
    bytes.len()
}

fn skip_block_comment(sql: &str, mut i: usize) -> usize {
    let bytes = sql.as_bytes();
    while i + 1 < bytes.len() {
        if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            return i + 2;
        }
        i += char_len(sql, i);
    }
    bytes.len()
}

fn skip_quoted(sql: &str, start: usize) -> usize {
    let bytes = sql.as_bytes();
    let quote = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        // Backslash escapes apply to string literals, not backtick identifiers.
        if b == b'\\' && quote != b'`' {
            i += 1;
            if i < bytes.len() {
                i += char_len(sql, i);
            }
            continue;
        }
        if b == quote {
            // Doubled quote (`''`, `""`, `` `` ``) is an escaped quote.
            if i + 1 < bytes.len() && bytes[i + 1] == quote {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += char_len(sql, i);
    }
    bytes.len()
}

fn char_len(sql: &str, i: usize) -> usize {
    sql[i..].chars().next().map(char::len_utf8).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_ignores_literals_and_comments() {
        assert_eq!(
            split_statements("SELECT 1; SELECT 2"),
            ["SELECT 1", " SELECT 2"]
        );
        assert_eq!(split_statements("SELECT ';' AS a"), ["SELECT ';' AS a"]);
        assert_eq!(
            split_statements("SELECT 'it''s;ok' /* ; */ -- ;\n; SELECT 2;"),
            ["SELECT 'it''s;ok' /* ; */ -- ;\n", " SELECT 2"]
        );
        assert_eq!(
            split_statements("SELECT `a;b` FROM t"),
            ["SELECT `a;b` FROM t"]
        );
        assert_eq!(
            split_statements("SELECT 1--2; SELECT 3"),
            ["SELECT 1--2", " SELECT 3"]
        );
    }

    #[test]
    fn placeholders_skip_literals_and_comments() {
        assert_eq!(
            count_placeholders("SELECT ?, '?', \"?\", `?`, /* ? */ ? -- ?\n"),
            2
        );
        let bound = bind_placeholders(
            "SELECT ?, ?, ? /* ? */",
            &[
                Datum::I64(-7),
                Datum::Bytes(b"O'Brien\\x".to_vec()),
                Datum::Null,
            ],
        )
        .unwrap();
        assert_eq!(bound, "SELECT -7, 'O''Brien\\\\x', NULL /* ? */");
    }

    #[test]
    fn bind_renders_all_datum_variants() {
        use sealdb_types::{MyDecimal, Time, TimeType};
        let time = Time {
            tp: TimeType::Datetime,
            ..Time::new(2024, 1, 2, 3, 4, 5)
        };
        let bound = bind_placeholders(
            "SELECT ?, ?, ?, ?, ?, ?",
            &[
                Datum::Bool(true),
                Datum::U64(42),
                Datum::F64(1.5),
                Datum::Decimal(MyDecimal::parse("12.50").unwrap()),
                Datum::Time(time),
                Datum::Bytes(vec![0, 1, 255]),
            ],
        )
        .unwrap();
        assert_eq!(
            bound,
            "SELECT true, 42, 1.5, 12.50, '2024-01-02 03:04:05', X'0001FF'"
        );
    }

    #[test]
    fn bind_rejects_arity_mismatch() {
        let err = bind_placeholders("SELECT ?, ?", &[Datum::I64(1)]).unwrap_err();
        assert_eq!(err.code, ERR_WRONG_ARGUMENTS);
    }
}
