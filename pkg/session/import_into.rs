// `IMPORT INTO … FROM …` option validation.
//
// TiDB parses the statement into `ast.ImportIntoStmt` and validates the
// `FORMAT` / `WITH` options before scheduling an import job. SealDB keeps the
// statement as raw SQL (there is no importer backend), so the same checks run
// over a tiny scanner here: unknown / duplicate / out-of-range options must
// fail with TiDB's 8156–8166 error codes instead of silently succeeding.

use sealdb_errno::{ERR_UNKNOWN_ERROR, Error, Result};

const ERR_EMPTY_INFILE: i32 = 8156;
const ERR_UNSUPPORTED_FORMAT: i32 = 8157;
const ERR_UNKNOWN_OPTION: i32 = 8163;
const ERR_INVALID_OPTION_VALUE: i32 = 8164;
const ERR_DUPLICATE_OPTION: i32 = 8165;
const ERR_UNSUPPORTED_OPTION: i32 = 8166;

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Str(String),
    Int(i64, String),
    Bool,
    Null,
    Ident(String),
}

#[derive(Clone, Debug)]
struct ImportOption {
    name: String,
    value: Option<Value>,
}

#[derive(Clone, Debug)]
pub struct ParsedImport {
    pub infile: String,
    pub infile_was_string: bool,
    pub format: Option<String>,
    options: Vec<ImportOption>,
}

/// Options that only exist for the CSV format (TiDB `importer.Options`).
const CSV_ONLY: &[&str] = &[
    "character_set",
    "fields_terminated_by",
    "fields_enclosed_by",
    "fields_escaped_by",
    "fields_defined_null_by",
    "lines_terminated_by",
    "skip_rows",
];

/// Parse the raw statement text. A malformed statement reports 1064, matching
/// the parser bridge's syntax-error path.
pub fn parse(raw_sql: &str) -> Result<ParsedImport> {
    let bytes = raw_sql.as_bytes();
    let syntax = || {
        Error::new(
            1064,
            "You have an error in your SQL syntax: invalid IMPORT INTO statement",
        )
    };
    let mut i = skip_ws(bytes, 0);
    if !keyword_at(bytes, i, "IMPORT") {
        return Err(syntax());
    }
    i = skip_ws(bytes, i + "IMPORT".len());
    if !keyword_at(bytes, i, "INTO") {
        return Err(syntax());
    }
    i += "INTO".len();
    // Skip the target table (possibly schema-qualified) and an optional
    // `PARTITION (…)` clause up to the top-level `FROM`.
    let from = find_top_level_keyword(bytes, i, "FROM").ok_or_else(syntax)?;
    i = skip_ws(bytes, from + "FROM".len());
    let (infile, consumed) = read_string(bytes, i).ok_or_else(syntax)?;
    i = skip_ws(bytes, consumed);
    let mut parsed = ParsedImport {
        infile,
        infile_was_string: true,
        format: None,
        options: Vec::new(),
    };
    if keyword_at(bytes, i, "FORMAT") {
        i = skip_ws(bytes, i + "FORMAT".len());
        if bytes.get(i) == Some(&b'=') {
            i = skip_ws(bytes, i + 1);
        }
        let (format, consumed) = read_string(bytes, i).ok_or_else(syntax)?;
        parsed.format = Some(format);
        i = skip_ws(bytes, consumed);
    }
    if keyword_at(bytes, i, "WITH") {
        i = skip_ws(bytes, i + "WITH".len());
        loop {
            let (name, consumed) = read_ident(bytes, i).ok_or_else(syntax)?;
            i = skip_ws(bytes, consumed);
            let mut value = None;
            if bytes.get(i) == Some(&b'=') {
                i = skip_ws(bytes, i + 1);
                let (v, consumed) = read_value(bytes, i).ok_or_else(syntax)?;
                value = Some(v);
                i = skip_ws(bytes, consumed);
            }
            parsed.options.push(ImportOption {
                name: name.to_ascii_lowercase(),
                value,
            });
            if bytes.get(i) == Some(&b',') {
                i = skip_ws(bytes, i + 1);
                continue;
            }
            break;
        }
    }
    Ok(parsed)
}

/// Validate the options in TiDB's order: empty INFILE, FORMAT, per-option name
/// / duplicate / value, then CSV-only options under a non-CSV format.
pub fn validate(parsed: &ParsedImport) -> Result<()> {
    if parsed.infile.is_empty() {
        return Err(Error::new(
            ERR_EMPTY_INFILE,
            "The value of INFILE must not be empty when LOAD DATA from LOCAL",
        ));
    }
    let format = parsed
        .format
        .as_deref()
        .unwrap_or("csv")
        .to_ascii_lowercase();
    if !matches!(format.as_str(), "csv" | "parquet" | "sql") {
        return Err(Error::new(
            ERR_UNSUPPORTED_FORMAT,
            format!(
                "The FORMAT '{}' is not supported",
                parsed.format.as_deref().unwrap_or("")
            ),
        ));
    }
    let mut seen: Vec<&str> = Vec::new();
    for option in &parsed.options {
        if !known_option(&option.name) {
            return Err(Error::new(
                ERR_UNKNOWN_OPTION,
                format!("Unknown option {}", option.name),
            ));
        }
        if seen.contains(&option.name.as_str()) {
            return Err(Error::new(
                ERR_DUPLICATE_OPTION,
                format!("Option {} specified more than once", option.name),
            ));
        }
        seen.push(&option.name);
        if !valid_value(&option.name, option.value.as_ref(), &format) {
            return Err(Error::new(
                ERR_INVALID_OPTION_VALUE,
                format!("Invalid option value for {}", option.name),
            ));
        }
    }
    if format != "csv" {
        for option in &parsed.options {
            if option.name == "split_file" || CSV_ONLY.contains(&option.name.as_str()) {
                return Err(Error::new(
                    ERR_UNSUPPORTED_OPTION,
                    format!("Unsupported option {} for non-CSV format", option.name),
                ));
            }
        }
    }
    // TiDB `importer.Options.Adjust`: `SPLIT_FILE` requires the line terminator
    // (it is what "lines" are split on) and limits the header skip to one row.
    let option = |name: &str| parsed.options.iter().find(|o| o.name == name);
    if format == "csv" && option("split_file").is_some() {
        if option("skip_rows").is_some_and(|o| matches!(&o.value, Some(Value::Int(n, _)) if *n > 1))
        {
            return Err(Error::new(
                ERR_INVALID_OPTION_VALUE,
                "Invalid option value for skip_rows, should be <= 1 when split-file is enabled",
            ));
        }
        let line_terminator_empty = option("lines_terminated_by")
            .is_none_or(|o| !matches!(&o.value, Some(Value::Str(s)) if !s.is_empty()));
        if line_terminator_empty {
            return Err(Error::new(
                ERR_INVALID_OPTION_VALUE,
                "Invalid option value for lines_terminated_by, should not be empty when use split_file",
            ));
        }
    }
    Ok(())
}

fn known_option(name: &str) -> bool {
    matches!(
        name,
        "detached"
            | "character_set"
            | "fields_terminated_by"
            | "fields_enclosed_by"
            | "fields_escaped_by"
            | "fields_defined_null_by"
            | "lines_terminated_by"
            | "skip_rows"
            | "split_file"
            | "disk_quota"
            | "thread"
            | "max_write_speed"
            | "checksum_table"
            | "record_errors"
            | "cloud_storage_uri"
    )
}

fn valid_value(name: &str, value: Option<&Value>, _format: &str) -> bool {
    match name {
        "detached" => matches!(value, None | Some(Value::Bool)),
        "character_set" => {
            matches!(value, Some(Value::Str(s)) if known_charset(s))
        }
        "fields_terminated_by" | "fields_defined_null_by" | "lines_terminated_by" => {
            matches!(value, Some(Value::Str(s)) if !s.is_empty())
        }
        "fields_enclosed_by" | "fields_escaped_by" => {
            // One character at most (or the empty string, i.e. disabled).
            matches!(value, Some(Value::Str(s)) if s.chars().count() <= 1)
        }
        "skip_rows" => matches!(value, Some(Value::Int(n, _)) if *n >= 0),
        // `SPLIT_FILE` is a bare flag on CSV imports. A non-CSV format is
        // rejected as an unsupported option after the per-option loop.
        "split_file" => matches!(value, None | Some(Value::Bool)),
        "disk_quota" => matches!(value, Some(Value::Str(s)) if is_size(s)),
        "thread" => matches!(value, Some(Value::Int(n, _)) if *n > 0),
        "max_write_speed" => matches!(value, Some(Value::Int(n, _)) if *n > 0),
        "checksum_table" => {
            matches!(value, Some(Value::Str(s)) if !s.is_empty() && is_identifier(s))
        }
        "record_errors" => matches!(value, Some(Value::Int(n, _)) if *n >= 0),
        "cloud_storage_uri" => {
            matches!(value, Some(Value::Str(s)) if has_storage_scheme(s))
        }
        _ => false,
    }
}

fn known_charset(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "utf8"
            | "utf8mb3"
            | "utf8mb4"
            | "gbk"
            | "gb18030"
            | "gb2312"
            | "big5"
            | "binary"
            | "ascii"
            | "latin1"
            | "sjis"
            | "ujis"
            | "euckr"
            | "cp1250"
            | "cp1251"
    )
}

/// `220MiB` / `1GiB` / `100MB` style size, optionally bare bytes.
fn is_size(text: &str) -> bool {
    let split = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    if number.is_empty() || number.parse::<f64>().is_err() {
        return false;
    }
    matches!(
        unit.to_ascii_lowercase().as_str(),
        "" | "b" | "kb" | "mb" | "gb" | "tb" | "kib" | "mib" | "gib" | "tib"
    )
}

fn is_identifier(text: &str) -> bool {
    text.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

fn has_storage_scheme(uri: &str) -> bool {
    let lower = uri.to_ascii_lowercase();
    ["s3://", "gs://", "gcs://", "oss://", "cos://", "file://"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn keyword_at(bytes: &[u8], i: usize, word: &str) -> bool {
    let end = i + word.len();
    bytes.len() >= end
        && bytes[i..end].eq_ignore_ascii_case(word.as_bytes())
        && (end == bytes.len() || !is_ident_byte(bytes[end]))
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// Locate `word` at parenthesis depth 0, skipping string literals and quoted
/// identifiers.
fn find_top_level_keyword(bytes: &[u8], start: usize, word: &str) -> Option<usize> {
    let mut i = start;
    let mut depth = 0i32;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'\'' {
                        if bytes.get(i + 1) == Some(&b'\'') {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            b'`' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'`' {
                    i += 1;
                }
                i += 1;
                continue;
            }
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ if depth == 0 && keyword_at(bytes, i, word) => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

fn read_string(bytes: &[u8], i: usize) -> Option<(String, usize)> {
    if bytes.get(i) != Some(&b'\'') {
        return None;
    }
    let mut out = String::new();
    let mut j = i + 1;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' if j + 1 < bytes.len() => {
                let escaped = bytes[j + 1];
                out.push(match escaped {
                    b'n' => '\n',
                    b't' => '\t',
                    b'r' => '\r',
                    b'0' => '\0',
                    other => other as char,
                });
                j += 2;
            }
            b'\'' => {
                if bytes.get(j + 1) == Some(&b'\'') {
                    out.push('\'');
                    j += 2;
                    continue;
                }
                return Some((out, j + 1));
            }
            b => {
                out.push(b as char);
                j += 1;
            }
        }
    }
    None
}

fn read_ident(bytes: &[u8], i: usize) -> Option<(String, usize)> {
    if bytes.get(i) == Some(&b'`') {
        let mut out = String::new();
        let mut j = i + 1;
        while j < bytes.len() {
            if bytes[j] == b'`' {
                if bytes.get(j + 1) == Some(&b'`') {
                    out.push('`');
                    j += 2;
                    continue;
                }
                return Some((out, j + 1));
            }
            out.push(bytes[j] as char);
            j += 1;
        }
        return None;
    }
    let mut j = i;
    while j < bytes.len() && (is_ident_byte(bytes[j]) || bytes[j] == b'-') {
        j += 1;
    }
    if j == i {
        return None;
    }
    Some((String::from_utf8_lossy(&bytes[i..j]).into_owned(), j))
}

fn read_value(bytes: &[u8], i: usize) -> Option<(Value, usize)> {
    if bytes.get(i) == Some(&b'\'') {
        let (text, end) = read_string(bytes, i)?;
        return Some((Value::Str(text), end));
    }
    if bytes.get(i) == Some(&b'-') || bytes.get(i).is_some_and(|b| b.is_ascii_digit()) {
        let mut j = i;
        if bytes.get(j) == Some(&b'-') {
            j += 1;
        }
        let start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j == start {
            return None;
        }
        let text = String::from_utf8_lossy(&bytes[i..j]).into_owned();
        let number = text.parse::<i64>().ok()?;
        return Some((Value::Int(number, text), j));
    }
    let (word, end) = read_ident(bytes, i)?;
    let lower = word.to_ascii_lowercase();
    let value = match lower.as_str() {
        "true" | "false" => Value::Bool,
        "null" => Value::Null,
        _ => Value::Ident(word),
    };
    Some((value, end))
}

/// `IMPORT INTO` inside an explicit transaction is rejected by the importer
/// before any option handling.
pub fn reject_explicit_txn(in_txn: bool) -> Result<()> {
    if in_txn {
        return Err(Error::new(
            ERR_UNKNOWN_ERROR,
            "cannot run IMPORT INTO in explicit transaction",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(sql: &str) -> Result<()> {
        let parsed = parse(sql)?;
        validate(&parsed)
    }

    #[test]
    fn unknown_and_duplicate_options() {
        assert_eq!(
            check("import into t from '/f.csv' with xx=1")
                .unwrap_err()
                .code,
            8163
        );
        assert_eq!(
            check("import into t from '/f.csv' with detached, detached")
                .unwrap_err()
                .code,
            8165
        );
    }

    #[test]
    fn invalid_values() {
        for sql in [
            "import into t from '/f.csv' with detached=1",
            "import into t from '/f.csv' with character_set",
            "import into t from '/f.csv' with character_set='aa'",
            "import into t from '/f.csv' with skip_rows=-1",
            "import into t from '/f.csv' with split_file",
            "import into t from '/f.csv' with thread=0",
            "import into t from '/f.csv' with checksum_table=''",
            "import into t from '/f.csv' with cloud_storage_uri='http://sdsd'",
            "import into t from '/f.csv' with disk_quota='220MiBxxx'",
            "import into t from '/f.csv' with record_errors='111aa'",
            "import into t from '/f.csv' with max_write_speed=false",
        ] {
            assert_eq!(check(sql).unwrap_err().code, 8164, "{sql}");
        }
    }

    #[test]
    fn format_specific_options() {
        for sql in [
            "import into t from '/f.csv' format 'parquet' with character_set='utf8'",
            "import into t from '/f.csv' format 'sql' with fields_terminated_by='a'",
            "import into t from '/f.csv' format 'parquet' with skip_rows=1",
            "import into t from '/f.csv' format 'sql' with split_file",
        ] {
            assert_eq!(check(sql).unwrap_err().code, 8166, "{sql}");
        }
    }

    #[test]
    fn infile_and_format() {
        assert_eq!(check("import into t from ''").unwrap_err().code, 8156);
        assert_eq!(
            check("import into t from '/a.csv' format 'xx'")
                .unwrap_err()
                .code,
            8157
        );
        assert!(check("import into t from '/file.csv'").is_ok());
        assert!(check("import into t from '/f.csv' with detached=true, skip_rows=0").is_ok());
    }
}
