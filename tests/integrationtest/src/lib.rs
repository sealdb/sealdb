//! TiDB-style SQL integration tester (`tests/integrationtest`).
//!
//! Reads `t/**/*.test`, executes each statement through `Session`, and
//! compares against `r/**/*.result` in mysql-tester form.
//!
//! Suite selection is gated by `project/regression/manifest.json`:
//! - default / CI: `green` + `local`
//! - `SEALDB_ITEST_RUN_IN_PROGRESS=1`: also `in_progress`
//! - `SEALDB_ITEST_RUN_PENDING=1`: also `pending` (expect failures; TDD triage)
//! - `deferred` never runs unless `--status deferred` explicitly
//!
//! Authoritative goldens come from TiDB (`project/scripts/record_tidb_itest.sh`).
//! SealDB `--record` requires `SEALDB_ITEST_ALLOW_SEALDB_RECORD=1` and refuses
//! non-`local/` suites.

mod fixtures;

use sealdb_config::Config;
use sealdb_domain::Domain;
use sealdb_errno::{Error, Result};
use sealdb_session::Session;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoreBackend {
    Memory,
    Tikv,
}

impl StoreBackend {
    pub fn parse_list(raw: &str) -> Result<Vec<Self>> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "both" | "all" => Ok(vec![Self::Memory, Self::Tikv]),
            "memory" | "mem" => Ok(vec![Self::Memory]),
            "tikv" => Ok(vec![Self::Tikv]),
            other => Err(Error::new(
                sealdb_errno::ERR_UNKNOWN_ERROR,
                format!("unknown store {other:?}; expected memory, tikv, or both"),
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Tikv => "tikv",
        }
    }
}

#[derive(Clone, Debug)]
pub struct RunOptions {
    pub record: bool,
    pub filter: Option<String>,
    pub stores: Vec<StoreBackend>,
    pub require_tikv: bool,
    pub pd: Option<String>,
    /// If set, only suites whose manifest status is in this list.
    pub statuses: Option<Vec<String>>,
    /// If set, only suites whose manifest wave is in this list (e.g. R1).
    pub waves: Option<Vec<String>>,
    /// When true, missing golden is a hard error (default). When false, skip.
    pub require_golden: bool,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            record: false,
            filter: None,
            stores: vec![StoreBackend::Memory, StoreBackend::Tikv],
            require_tikv: require_tikv_from_env(),
            pd: None,
            statuses: None,
            waves: None,
            require_golden: true,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RunReport {
    pub memory: usize,
    pub tikv: usize,
    pub tikv_skipped: bool,
    pub skipped_suites: usize,
}

impl RunReport {
    pub fn ran(&self) -> usize {
        self.memory + self.tikv
    }
}

#[derive(Clone, Debug)]
pub struct Step {
    pub sql: String,
    pub expected_error: Option<i32>,
    pub sorted: bool,
    /// When true, append session warnings after the result (TiDB `--enable_warnings`).
    pub show_warnings: bool,
    /// TiDB `--echo …` — emit this line into the result (no SQL execution).
    pub echo: Option<String>,
    /// TiDB `--disable_result_log`: echo the statement but suppress its rows.
    pub log_result: bool,
    /// TiDB `--enable_info`: print `affected rows:` and the OK-packet info string.
    pub show_info: bool,
    /// TiDB `--replace_regex /pat/repl/` applied to this statement's result.
    pub replace_regex: Vec<(regex::Regex, String)>,
    /// TiDB `--replace_column N text …` (1-based): overwrite those result
    /// columns, e.g. the memory/disk numbers of `EXPLAIN ANALYZE`.
    pub replace_column: Vec<(usize, String)>,
    /// mysql-tester session directive (`connect` / `connection` / `disconnect`).
    pub directive: Option<SessionDirective>,
}

/// mysql-tester connection directives. They emit no result rows, so the golden
/// file only shows the statements that run on the named connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionDirective {
    /// `connect (name, host, user, pass, db)`
    Connect {
        name: String,
        /// Client host the session logs in from (TiDB resolves the account by
        /// host pattern, e.g. `myuser@localhost`).
        host: String,
        /// Login user; empty keeps the default (root) identity.
        user: String,
        /// Initial database for the new session.
        db: String,
    },
    /// `connection name`
    Connection(String),
    /// `disconnect name`
    Disconnect(String),
}

/// Parse a bare `connect` / `connection` / `disconnect` line. Returns `None`
/// for ordinary SQL so the statement buffer path keeps working.
fn parse_session_directive(line: &str) -> Option<SessionDirective> {
    fn name_of(raw: &str) -> Option<String> {
        let raw = raw.trim();
        let raw = raw.strip_prefix('(').unwrap_or(raw);
        let name = raw
            .split([',', ')', ';', ' ', '\t'])
            .find(|t| !t.is_empty())?
            .trim_matches(['\'', '"']);
        (!name.is_empty()).then(|| name.to_string())
    }
    let line = line.trim();
    for (keyword, make) in [
        (
            "connection",
            SessionDirective::Connection as fn(String) -> SessionDirective,
        ),
        ("disconnect", SessionDirective::Disconnect),
    ] {
        let Some(rest) = strip_prefix_ci(line, keyword) else {
            continue;
        };
        // `connect` must be a whole word (`connection` is matched above).
        if rest
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        return name_of(rest).map(make);
    }
    // `connect (name, host, user, pass, db)` — TiDB mysql-tester opens the
    // session as `user` (privilege checks run as that identity).
    let rest = strip_prefix_ci(line, "connect")?;
    if rest
        .chars()
        .next()
        .is_some_and(|c| c.is_alphanumeric() || c == '_')
    {
        return None;
    }
    let name = name_of(rest)?;
    let mut parts = rest
        .trim()
        .trim_start_matches('(')
        .trim_end_matches([')', ';'])
        .split(',');
    let _ = parts.next(); // name
    let host = parts.next().unwrap_or("").trim().trim_matches(['\'', '"']);
    let user = parts.next().unwrap_or("").trim().trim_matches(['\'', '"']);
    let _ = parts.next(); // password
    let db = parts
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches(['\'', '"'])
        .to_string();
    Some(SessionDirective::Connect {
        name,
        host: host.to_string(),
        user: user.to_string(),
        db,
    })
}

#[derive(Clone, Debug)]
pub struct Suite {
    pub name: String,
    pub test_path: PathBuf,
    pub result_path: PathBuf,
    pub steps: Vec<Step>,
    pub status: String,
    pub wave: String,
    pub owner_hint: String,
    pub skip_tikv: bool,
    /// Statements replayed (silently) before the suite's first `t/*.test`
    /// statement. Used to reproduce the session state TiDB's single-connection
    /// mysql-tester run leaked into a golden (see project/parity-discipline.md).
    pub session_init: Vec<String>,
    /// Set when `t/*.test` uses directives SealDB cannot parse yet.
    pub load_error: Option<String>,
}
#[derive(Debug, Deserialize)]
struct ManifestFile {
    suites: Vec<ManifestSuite>,
}

#[derive(Debug, Deserialize)]
pub struct ManifestSuite {
    pub name: String,
    pub wave: String,
    pub status: String,
    #[serde(default)]
    pub owner_hint: String,
    /// When true, suite is skipped on TiKV (e.g. SAVEPOINT until driver parity).
    #[serde(default)]
    pub skip_tikv: bool,
    /// Session statements applied before the suite runs, for goldens recorded
    /// under a session whose variables leaked from an earlier corpus file.
    #[serde(default)]
    pub session_init: Vec<String>,
    /// Explicit golden path (relative to `tests/integrationtest`), for suites
    /// whose TiDB goldens are config variants such as `<name>_enabled.result`.
    #[serde(default)]
    pub result: Option<String>,
}
pub fn testdata_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

pub fn workspace_root() -> PathBuf {
    testdata_root()
        .parent()
        .and_then(|p| p.parent())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn manifest_path() -> PathBuf {
    workspace_root().join("project/regression/manifest.json")
}

pub fn load_manifest(path: &Path) -> Result<HashMap<String, ManifestSuite>> {
    if !path.is_file() {
        return Ok(HashMap::new());
    }
    let raw = fs::read_to_string(path)
        .map_err(|e| Error::new(sealdb_errno::ERR_UNKNOWN_ERROR, e.to_string()))?;
    let doc: ManifestFile = serde_json::from_str(&raw)
        .map_err(|e| Error::new(sealdb_errno::ERR_UNKNOWN_ERROR, format!("manifest: {e}")))?;
    Ok(doc
        .suites
        .into_iter()
        .map(|s| (s.name.clone(), s))
        .collect())
}

fn default_status_allowlist() -> HashSet<String> {
    let mut set = HashSet::from(["green".to_string(), "local".to_string()]);
    if env_flag("SEALDB_ITEST_RUN_IN_PROGRESS") {
        set.insert("in_progress".to_string());
    }
    if env_flag("SEALDB_ITEST_RUN_PENDING") {
        set.insert("pending".to_string());
    }
    if env_flag("SEALDB_ITEST_RUN_DEFERRED") {
        set.insert("deferred".to_string());
    }
    set
}

fn env_flag(name: &str) -> bool {
    matches!(
        std::env::var(name)
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes"
    )
}

/// Whether a source line terminates a SQL statement: a `;` outside string
/// literals followed only by whitespace and/or a `#`/`--` comment. Goldens
/// echo the trailing comment (`explain ...;  # expected ...`) while still
/// running the statement on its own line.
fn statement_completed(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    let mut last_semi: Option<usize> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && q != b'`' {
                i += 2;
                continue;
            }
            if b == q {
                // A doubled quote is an escaped quote inside the literal.
                if i + 1 < bytes.len() && bytes[i + 1] == q {
                    i += 2;
                    continue;
                }
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' | b'`' => quote = Some(b),
            b';' => last_semi = Some(i),
            _ => {}
        }
        i += 1;
    }
    let Some(pos) = last_semi else {
        // Some upstream cases end in a trailing `-- ...;` comment whose
        // apostrophe or semicolon confuses quote scanning; mysql-tester still
        // terminates the statement when the line ends with `;`.
        return line.trim_end().ends_with(';');
    };
    let rest = line[pos + 1..].trim();
    rest.is_empty() || rest.starts_with('#') || rest.starts_with("--")
}

pub fn parse_test(src: &str) -> Result<Vec<Step>> {
    let mut steps = Vec::new();
    let mut buf = String::new();
    let mut expected_error = None;
    let mut sorted = false;
    let mut warnings_enabled = false;
    let mut result_log = true;
    let mut info_enabled = false;
    let mut replace_regex: Vec<(regex::Regex, String)> = Vec::new();
    let mut replace_column: Vec<(usize, String)> = Vec::new();
    for line in src.lines() {
        let trimmed = line.trim();
        // TiDB mysql-tester drops blank lines inside multi-line statements, so
        // the echoed statement (and golden) has no interior empty lines.
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') || trimmed.starts_with("//") {
            continue;
        }
        if let Some(rest) = strip_prefix_ci(trimmed, "--") {
            // `--echo <text>` is emitted verbatim (a trailing `;` is part of the
            // text, unlike directive syntax).
            if let Some(msg) = strip_prefix_ci(rest.trim_start(), "echo") {
                steps.push(Step {
                    sql: String::new(),
                    expected_error: None,
                    sorted: false,
                    show_warnings: false,
                    echo: Some(msg.trim_start().to_string()),
                    log_result: true,
                    show_info: false,
                    replace_regex: Vec::new(),
                    replace_column: Vec::new(),
                    directive: None,
                });
                continue;
            }
            // mysql-tester directives may be written without the usual space and
            // with a trailing `;` (`--enable_warnings;`).
            let rest = rest.trim().trim_end_matches(';').trim();
            if let Some(codes) = strip_prefix_ci(rest, "error") {
                expected_error = parse_error_code(codes.trim())?;
                continue;
            }
            if rest.eq_ignore_ascii_case("sorted_result") {
                sorted = true;
                continue;
            }
            if rest.eq_ignore_ascii_case("disable_result_log") {
                result_log = false;
                continue;
            }
            if rest.eq_ignore_ascii_case("enable_result_log") {
                result_log = true;
                continue;
            }
            if let Some(spec) = strip_prefix_ci(rest, "replace_regex") {
                replace_regex = parse_replace_regex(spec.trim())?;
                continue;
            }
            if let Some(spec) = strip_prefix_ci(rest, "replace_column") {
                replace_column = parse_replace_column(spec.trim())?;
                continue;
            }
            if rest.eq_ignore_ascii_case("enable_info") {
                info_enabled = true;
                continue;
            }
            if rest.eq_ignore_ascii_case("disable_info") {
                info_enabled = false;
                continue;
            }
            if rest.eq_ignore_ascii_case("enable_warnings") {
                warnings_enabled = true;
                continue;
            }
            if rest.eq_ignore_ascii_case("disable_warnings") {
                warnings_enabled = false;
                continue;
            }
            // TiDB directives we do not yet honor: skip with clear error on use.
            if rest.eq_ignore_ascii_case("enable_query_log")
                || rest.eq_ignore_ascii_case("disable_query_log")
                || strip_prefix_ci(rest, "sleep").is_some()
            {
                return Err(Error::unsupported(format!("test directive -- {rest}")));
            }
            return Err(Error::unsupported(format!("test directive -- {rest}")));
        }
        // Session directives are standalone lines that emit no rows.
        if buf.trim().is_empty()
            && let Some(directive) = parse_session_directive(trimmed)
        {
            steps.push(Step {
                sql: String::new(),
                expected_error: None,
                sorted: false,
                show_warnings: false,
                echo: None,
                log_result: true,
                show_info: false,
                replace_regex: Vec::new(),
                replace_column: Vec::new(),
                directive: Some(directive),
            });
            continue;
        }
        // A few upstream tests omit the semicolon after a standalone `SET` /
        // `USE` line; flush it so the following statement is not glued into
        // the same parse (`SET ...\nDELETE ...` is not valid SQL).
        if !buf.is_empty() && !buf.contains(';') {
            let first = buf
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let standalone_show_warnings =
                first == "show" && buf.eq_ignore_ascii_case("show warnings");
            if matches!(first.as_str(), "set" | "use") || standalone_show_warnings {
                steps.push(Step {
                    sql: buf.trim().to_string(),
                    expected_error,
                    sorted,
                    show_warnings: warnings_enabled,
                    echo: None,
                    log_result: result_log,
                    show_info: info_enabled,
                    replace_regex: std::mem::take(&mut replace_regex),
                    replace_column: std::mem::take(&mut replace_column),
                    directive: None,
                });
                buf.clear();
                expected_error = None;
                sorted = false;
            }
        }
        if !buf.is_empty() {
            buf.push('\n');
        }
        // TiDB mysql-tester strips leading whitespace on each SQL line in
        // result files (CREATE TABLE columns appear flush-left).
        buf.push_str(trimmed);
        if statement_completed(trimmed) {
            // A standalone `;` is an empty statement: mysql-tester skips it
            // (no echo, no server round-trip), so do not execute `;`.
            if buf.trim().trim_matches(';').trim().is_empty() {
                buf.clear();
                expected_error = None;
                sorted = false;
                continue;
            }
            steps.push(Step {
                sql: buf.trim().to_string(),
                expected_error,
                sorted,
                show_warnings: warnings_enabled,
                echo: None,
                log_result: result_log,
                show_info: info_enabled,
                replace_regex: std::mem::take(&mut replace_regex),
                replace_column: std::mem::take(&mut replace_column),
                directive: None,
            });
            buf.clear();
            expected_error = None;
            sorted = false;
        }
    }
    // mysql-tester executes the trailing buffer at EOF, so a `.test` file may
    // end without `;` (`explain_complex_stats` ends on `set @@sql_mode=default`).
    if !buf.trim().is_empty() {
        steps.push(Step {
            sql: buf.trim().to_string(),
            expected_error,
            sorted,
            show_warnings: warnings_enabled,
            echo: None,
            log_result: result_log,
            show_info: info_enabled,
            replace_regex,
            replace_column,
            directive: None,
        });
    }
    Ok(steps)
}

/// Parse `--replace_regex /pat/repl/ [/pat/repl/ …]` into (regex, replacement) pairs.
fn parse_replace_regex(spec: &str) -> Result<Vec<(regex::Regex, String)>> {
    let chars: Vec<char> = spec.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        if chars[i] != '/' {
            return Err(Error::unsupported(format!(
                "test directive -- replace_regex {spec}"
            )));
        }
        i += 1;
        let mut pattern = String::new();
        while i < chars.len() && chars[i] != '/' {
            if chars[i] == '\\' && i + 1 < chars.len() && chars[i + 1] == '/' {
                pattern.push('/');
                i += 2;
                continue;
            }
            pattern.push(chars[i]);
            i += 1;
        }
        if i >= chars.len() {
            return Err(Error::unsupported(format!(
                "test directive -- replace_regex {spec}"
            )));
        }
        i += 1;
        let mut replacement = String::new();
        while i < chars.len() && chars[i] != '/' {
            if chars[i] == '\\' && i + 1 < chars.len() && chars[i + 1] == '/' {
                replacement.push('/');
                i += 2;
                continue;
            }
            replacement.push(chars[i]);
            i += 1;
        }
        if i < chars.len() {
            i += 1;
        }
        let compat = go_regex_compat(&pattern);
        let re = regex::Regex::new(&compat).map_err(|e| {
            Error::new(
                sealdb_errno::ERR_UNKNOWN_ERROR,
                format!("replace_regex pattern {pattern:?}: {e}"),
            )
        })?;
        out.push((re, replacement));
    }
    Ok(out)
}

/// TiDB applies `--replace_regex` with Go's RE2 syntax, where a `{` that does
/// not open a repetition (`{n}`, `{n,}`, `{n,m}`) is an ordinary character
/// (`, scan_detail: {.*}`). The `regex` crate rejects those, so escape them.
fn go_regex_compat(pattern: &str) -> std::borrow::Cow<'_, str> {
    let chars: Vec<char> = pattern.chars().collect();
    if !chars.contains(&'{') {
        return std::borrow::Cow::Borrowed(pattern);
    }
    let mut out = String::with_capacity(pattern.len() + 4);
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' {
            out.push(c);
            if let Some(next) = chars.get(i + 1) {
                out.push(*next);
            }
            i += 2;
            continue;
        }
        if c == '{' && !starts_repetition(&chars, i + 1) {
            out.push('\\');
        }
        out.push(c);
        i += 1;
    }
    std::borrow::Cow::Owned(out)
}

/// Whether `chars[i..]` opens a RE2 repetition: `{n}`, `{n,}`, `{n,m}`.
fn starts_repetition(chars: &[char], mut i: usize) -> bool {
    let digits = |i: &mut usize| {
        let start = *i;
        while *i < chars.len() && chars[*i].is_ascii_digit() {
            *i += 1;
        }
        *i > start
    };
    if !digits(&mut i) {
        return false;
    }
    match chars.get(i) {
        Some('}') => true,
        Some(',') => {
            i += 1;
            digits(&mut i);
            chars.get(i) == Some(&'}')
        }
        _ => false,
    }
}

/// Parse `--replace_column 6 <execution_info> 8 <memory>` into 1-based column
/// indexes paired with the placeholder that replaces their value.
fn parse_replace_column(spec: &str) -> Result<Vec<(usize, String)>> {
    let tokens: Vec<&str> = spec.split_whitespace().collect();
    if tokens.is_empty() || !tokens.len().is_multiple_of(2) {
        return Err(Error::unsupported(format!(
            "test directive -- replace_column {spec}"
        )));
    }
    let mut out = Vec::new();
    for pair in tokens.chunks(2) {
        let index: usize = pair[0]
            .parse()
            .map_err(|_| Error::unsupported(format!("test directive -- replace_column {spec}")))?;
        if index == 0 {
            return Err(Error::unsupported(format!(
                "test directive -- replace_column {spec}"
            )));
        }
        out.push((index - 1, pair[1].to_string()));
    }
    Ok(out)
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    // Slice by byte length, but only on a char boundary so non-ASCII SQL
    // (e.g. identifiers starting with an emoji) cannot panic.
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        s.get(prefix.len()..)
    } else {
        None
    }
}

fn parse_error_code(raw: &str) -> Result<Option<i32>> {
    let codes: Vec<&str> = raw.split([',', ' ']).filter(|s| !s.is_empty()).collect();
    if codes.len() > 1 {
        for code in &codes {
            code.parse::<i32>().map_err(|_| {
                Error::new(sealdb_errno::ERR_PARSE_ERROR, format!("bad --error {raw}"))
            })?;
        }
        // A list that includes 0 means "may fail" (e.g. MySQL/TiDB portability
        // shims): mysql-tester keeps the golden free of any error line, so the
        // failure is tolerated without logging it.
        if codes.contains(&"0") {
            return Ok(Some(-2));
        }
        return Ok(Some(-1));
    }
    let first = codes.first().copied().unwrap_or(raw);
    if let Ok(code) = first.parse::<i32>() {
        return Ok(Some(code));
    }
    // TiDB's mysql-tester also accepts symbolic names; the imported corpus
    // uses a handful of them.
    let code = match first {
        "ER_TABLEACCESS_DENIED_ERROR" | "ErrTableaccessDenied" => {
            sealdb_errno::ERR_TABLEACCESS_DENIED_ERROR
        }
        "ErrColumnaccessDenied" => sealdb_errno::ERR_COLUMNACCESS_DENIED_ERROR,
        "ErrSpecificAccessDenied" => sealdb_errno::ERR_SPECIFIC_ACCESS_DENIED_ERROR,
        "ErrCantCreateUserWithGrant" => sealdb_errno::ERR_CANT_CREATE_USER_WITH_GRANT,
        "ErrViewInvalid" => sealdb_errno::ERR_VIEW_INVALID_TABLE,
        _ => {
            return Err(Error::new(
                sealdb_errno::ERR_PARSE_ERROR,
                format!("bad --error {raw}"),
            ));
        }
    };
    Ok(Some(code))
}

pub fn load_suites(root: &Path) -> Result<Vec<Suite>> {
    let t_dir = root.join("t");
    if !t_dir.is_dir() {
        return Err(Error::new(
            sealdb_errno::ERR_UNKNOWN_ERROR,
            format!("missing {}", t_dir.display()),
        ));
    }
    let manifest = load_manifest(&manifest_path())?;
    let mut suites = Vec::new();
    collect_tests(&t_dir, &t_dir, root, &manifest, &mut suites)?;
    suites.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(suites)
}

fn collect_tests(
    dir: &Path,
    t_root: &Path,
    root: &Path,
    manifest: &HashMap<String, ManifestSuite>,
    out: &mut Vec<Suite>,
) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| Error::new(sealdb_errno::ERR_UNKNOWN_ERROR, e.to_string()))?
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|e| Error::new(sealdb_errno::ERR_UNKNOWN_ERROR, e.to_string()))?;
    entries.sort_by_key(|e| e.path());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_tests(&path, t_root, root, manifest, out)?;
            continue;
        }
        if path.extension().and_then(|s| s.to_str()) != Some("test") {
            continue;
        }
        let rel = path.strip_prefix(t_root).unwrap().with_extension("result");
        let name = rel.with_extension("").to_string_lossy().replace('\\', "/");
        let golden_name = manifest
            .get(&name)
            .and_then(|m| m.result.clone())
            .unwrap_or_else(|| rel.to_string_lossy().replace('\\', "/"));
        let (status, wave, owner_hint, skip_tikv, session_init) =
            if let Some(m) = manifest.get(&name) {
                (
                    m.status.clone(),
                    m.wave.clone(),
                    m.owner_hint.clone(),
                    m.skip_tikv,
                    m.session_init.clone(),
                )
            } else if name.starts_with("local/") {
                (
                    "local".to_string(),
                    "local".to_string(),
                    "sealdb smoke".to_string(),
                    name == "local/txn",
                    Vec::new(),
                )
            } else {
                (
                    "pending".to_string(),
                    "R7".to_string(),
                    String::new(),
                    false,
                    Vec::new(),
                )
            };
        let src = fs::read_to_string(&path)
            .map_err(|e| Error::new(sealdb_errno::ERR_UNKNOWN_ERROR, e.to_string()))?;
        let (steps, load_error) = match parse_test(&src) {
            Ok(s) => (s, None),
            Err(err) => (Vec::new(), Some(format!("suite {name}: {}", err.message))),
        };
        out.push(Suite {
            name,
            test_path: path,
            result_path: root.join(golden_name),
            steps,
            status,
            wave,
            owner_hint,
            skip_tikv,
            session_init,
            load_error,
        });
    }
    Ok(())
}

fn suite_allowed(suite: &Suite, opts: &RunOptions) -> bool {
    if let Some(filter) = opts.filter.as_deref() {
        // Exact name, or path suffix when filter contains `/`.
        // Bare `-t index_join` must not also match `globalindex/index_join`.
        let name = suite.name.as_str();
        let ok = if filter.contains('/') {
            name == filter || name.ends_with(filter) || name.ends_with(&format!("/{filter}"))
        } else {
            name == filter
        };
        if !ok {
            return false;
        }
    }
    if let Some(waves) = opts.waves.as_ref()
        && !waves.iter().any(|w| w.eq_ignore_ascii_case(&suite.wave))
    {
        return false;
    }
    let allow = opts
        .statuses
        .clone()
        .map(|v| v.into_iter().collect::<HashSet<_>>())
        .unwrap_or_else(default_status_allowlist);
    allow.contains(&suite.status)
}

fn require_tikv_from_env() -> bool {
    env_flag("SEALDB_ITEST_REQUIRE_TIKV")
}

fn unique_id_base() -> i64 {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    ((nanos.wrapping_add(seq.wrapping_mul(1_000_003))) % 1_000_000_000_000) as i64
}

fn open_storage(backend: StoreBackend, pd: Option<&str>) -> Result<Arc<dyn sealdb_kv::Storage>> {
    let cfg = Config::default()
        .with_store_name(Some(backend.as_str()))?
        .with_pd(pd);
    sealdb_store::open(&cfg)
}

fn new_session(storage: Arc<dyn sealdb_kv::Storage>) -> Session {
    // Privilege tables are live so `connect (...)` sessions run as the named
    // user (EXPLAIN/SHOW VIEW privilege checks). root holds global ALL.
    let session = Session::with_domain(Arc::new(
        Domain::with_storage_and_grant_table_id_base(storage, unique_id_base())
            .expect("domain meta load"),
    ));
    init_driver_session(&session);
    fixtures::install_session_hook(&session);
    session
}

/// Session state TiDB's `mysql-tester` installs on every connection before it
/// runs the corpus (`initConn` in mysql-tester/src/main.go). Goldens encode the
/// resulting state, so a fresh SealDB session has to start out the same way:
///
/// - `tidb_enable_clustered_index = 'int_only'`: a non-integer PRIMARY KEY
///   (`binary(2)`) stays a secondary unique index, so `EXPLAIN` prints
///   `table:t, index:PRIMARY(a)` instead of `clustered index:PRIMARY(a)`.
/// - `collation_connection = utf8mb4_general_ci`: `go-sql-driver/mysql` (what
///   mysql-tester connects with) sends `SET NAMES utf8mb4 COLLATE
///   utf8mb4_general_ci` during the handshake, and the goldens encode it:
///   string literals take that collation
///   (`COLLATION(ifnull(concat(NULL),'~'))` is `utf8mb4_general_ci`) and
///   `SHOW CREATE VIEW` records it for the session.
fn init_driver_session(session: &Session) {
    if let Err(err) = session.execute_stmt("SET @@session.tidb_enable_clustered_index = 'int_only'")
    {
        eprintln!(
            "[warn] session default tidb_enable_clustered_index: {} ({})",
            err.message, err.code
        );
    }
    if let Err(err) = session.execute_stmt("SET NAMES utf8mb4 COLLATE utf8mb4_general_ci") {
        eprintln!(
            "[warn] session default connection collation: {} ({})",
            err.message, err.code
        );
    }
}

pub fn run_suite(suite: &Suite, storage: Arc<dyn sealdb_kv::Storage>) -> Result<String> {
    if let Some(err) = suite.load_error.as_ref() {
        return Err(Error::unsupported(err.clone()));
    }
    let session = new_session(storage);
    // TiDB mysql-tester: database name = suite path with `/` → `__`
    // (`show` → `show`, `types/const` → `types__const`).
    let db = suite.name.replace('/', "__");
    // TiDB runs each test file against a fresh instance, so suites assume an
    // empty database and skip `DROP TABLE`. TiKV storage is persistent, so
    // recreate the suite database rather than inheriting an aborted run's tables.
    let _ = session.execute_stmt(&format!("DROP DATABASE IF EXISTS `{db}`"));
    let _ = session.execute_stmt(&format!("CREATE DATABASE IF NOT EXISTS `{db}`"));
    let _ = session.execute_stmt(&format!("USE `{db}`"));
    // Replay the recording session's leaked variables (manifest `session_init`):
    // TiDB's mysql-tester shares one connection across corpus files, so some
    // goldens encode a `SET` that lives in an earlier file. Not echoed, not
    // compared against the golden.
    for sql in &suite.session_init {
        if std::env::var_os("SEALDB_ITEST_TRACE").is_some() {
            eprintln!("[trace] session_init: {sql}");
        }
        session
            .execute_stmt(sql)
            .map_err(|e| Error::new(e.code, format!("session_init `{sql}`: {}", e.message)))?;
    }
    // `connect (conn1, …)` opens an extra session; all sessions share the same
    // Domain, so `SET GLOBAL` values (and storage) stay visible across them.
    let domain = session.domain();
    let mut sessions: std::collections::HashMap<String, Session> = std::collections::HashMap::new();
    sessions.insert("default".to_string(), session);
    let mut current = "default".to_string();
    let mut chunks = Vec::new();
    for step in &suite.steps {
        if let Some(directive) = &step.directive {
            match directive {
                SessionDirective::Connect {
                    name,
                    host,
                    user,
                    db,
                } => {
                    sessions.entry(name.clone()).or_insert_with(|| {
                        let session = Session::with_domain(Arc::clone(&domain));
                        init_driver_session(&session);
                        fixtures::install_session_hook(&session);
                        if !user.is_empty() {
                            session.set_current_user(domain.privilege().resolve_login(user, host));
                            // The mysql client dials 127.0.0.1 for `localhost`;
                            // TiDB reports that peer host in access-denied errors.
                            session.set_login_host(
                                if host.eq_ignore_ascii_case("localhost") || host.is_empty() {
                                    "127.0.0.1".to_string()
                                } else {
                                    host.clone()
                                },
                            );
                        }
                        if !db.is_empty() {
                            let _ = session.execute_stmt(&format!("USE `{db}`"));
                        }
                        session
                    });
                    current = name.clone();
                }
                SessionDirective::Connection(name) => {
                    if !sessions.contains_key(name) {
                        return Err(Error::new(
                            sealdb_errno::ERR_UNKNOWN_ERROR,
                            format!("connection '{name}' is not open"),
                        ));
                    }
                    current = name.clone();
                }
                SessionDirective::Disconnect(name) => {
                    sessions.remove(name);
                    if current == *name {
                        current = "default".to_string();
                    }
                }
            }
            continue;
        }
        let session = sessions.get(&current).ok_or_else(|| {
            Error::new(
                sealdb_errno::ERR_UNKNOWN_ERROR,
                format!("connection '{current}' is not open"),
            )
        })?;
        if std::env::var_os("SEALDB_ITEST_TRACE_STEPS").is_some() {
            eprintln!("[step] {}", step.sql.lines().next().unwrap_or(""));
        }
        chunks.push(run_step(session, step)?);
    }
    let mut out = chunks.join("\n");
    // mysql-tester terminates every statement block with a newline, and that
    // terminator is on top of whatever the block already ends with. A block
    // whose last cell carries a trailing newline (the `TRACE ... TARGET=
    // 'estimation'` JSON payload, a DOT `explain`) therefore records one blank
    // line in TiDB's result files.
    if !out.is_empty() {
        out.push('\n');
    }
    Ok(out)
}

/// `--sorted_result` ordering: mysql-tester compares raw cell bytes, and a SQL
/// NULL is a nil slice, so it sorts before every non-NULL value (and before the
/// empty string). Rendered `"NULL"` cells are therefore ordered first, with the
/// remaining cells compared bytewise.
fn sort_rows(rows: &mut [Vec<String>]) {
    fn cell_key(cell: &str) -> Option<&str> {
        (cell != "NULL").then_some(cell)
    }
    rows.sort_by(|a, b| {
        for (x, y) in a.iter().zip(b.iter()) {
            match (cell_key(x), cell_key(y)) {
                (None, None) => continue,
                (None, Some(_)) => return std::cmp::Ordering::Less,
                (Some(_), None) => return std::cmp::Ordering::Greater,
                (Some(x), Some(y)) => match x.as_bytes().cmp(y.as_bytes()) {
                    std::cmp::Ordering::Equal => continue,
                    other => return other,
                },
            }
        }
        a.len().cmp(&b.len())
    });
}

fn run_step(session: &Session, step: &Step) -> Result<String> {
    if let Some(msg) = &step.echo {
        return Ok(msg.clone());
    }
    // `SEALDB_ITEST_TRACE=1` prints each statement before it runs, so a panic
    // or abort still names the failing SQL.
    if std::env::var_os("SEALDB_ITEST_TRACE").is_some() {
        eprintln!("[trace] {}", step.sql);
    }
    let result = session.execute_stmt(&step.sql);
    if std::env::var_os("SEALDB_ITEST_TRACE").is_some() {
        match &result {
            Ok(qr) => eprintln!("[trace]   ok rows={}", qr.rows.len()),
            Err(e) => eprintln!("[trace]   err {} {}", e.code, e.message),
        }
    }
    match (result, step.expected_error) {
        (Ok(qr), Some(-1) | Some(-2) | None) => {
            if !step.log_result {
                return Ok(step.sql.clone());
            }
            let mut lines = vec![step.sql.clone()];
            if !qr.columns.is_empty() {
                lines.push(qr.columns.join("\t"));
                let mut rows = qr.display_rows();
                if step.sorted {
                    sort_rows(&mut rows);
                }
                for row in &mut rows {
                    for (index, placeholder) in &step.replace_column {
                        if let Some(cell) = row.get_mut(*index) {
                            *cell = placeholder.clone();
                        }
                    }
                }
                // TiDB applies `--replace_regex` to every cell, so a pattern
                // anchored with `.*` collapses that column only
                // (`.*num_rpc.*` → `<execution info>` stays in its row).
                for row in &mut rows {
                    for cell in row.iter_mut() {
                        for (re, replacement) in &step.replace_regex {
                            if re.is_match(cell) {
                                *cell = re.replace_all(cell, replacement.as_str()).into_owned();
                            }
                        }
                    }
                }
                for row in rows {
                    lines.push(row.join("\t"));
                }
            }
            if step.show_warnings && !qr.warnings.is_empty() {
                lines.push("Level\tCode\tMessage".into());
                for (code, msg) in &qr.warnings {
                    // Codes >= 1_000_000 are TiDB notes (e.g. `Using the
                    // bindSQL: …`); negative codes mark errors.
                    let mut line = if *code >= 1_000_000 {
                        format!("Note\t{}\t{msg}", code - 1_000_000)
                    } else if *code < 0 {
                        format!("Error\t{}\t{msg}", -code)
                    } else {
                        format!("Warning\t{code}\t{msg}")
                    };
                    for (re, replacement) in &step.replace_regex {
                        line = re.replace_all(&line, replacement.as_str()).into_owned();
                    }
                    lines.push(line);
                }
            }
            if step.show_info {
                let mut line = format!("affected rows: {}", qr.affected_rows);
                for (re, replacement) in &step.replace_regex {
                    line = re.replace_all(&line, replacement.as_str()).into_owned();
                }
                lines.push(line);
                let mut line = format!("info: {}", qr.info);
                for (re, replacement) in &step.replace_regex {
                    line = re.replace_all(&line, replacement.as_str()).into_owned();
                }
                lines.push(line);
            }
            Ok(lines.join("\n"))
        }
        (Ok(_), Some(code)) => {
            if std::env::var_os("SEALDB_ITEST_LENIENT_ERRORS").is_some() {
                Ok(format!("[missing error {code}] {}", step.sql))
            } else {
                Err(Error::new(
                    sealdb_errno::ERR_UNKNOWN_ERROR,
                    format!("expected error {code} for {}", step.sql),
                ))
            }
        }
        (Err(_), Some(-2)) => Ok(step.sql.clone()),
        (Err(_), Some(-1)) => Ok(format!("{}\nGot one of the listed errors", step.sql)),
        (Err(err), Some(code)) if err.code != code => {
            // Triage aid: `SEALDB_ITEST_LENIENT_ERRORS` keeps the run going so
            // the whole suite's actual output can be dumped in one pass.
            if std::env::var_os("SEALDB_ITEST_LENIENT_ERRORS").is_some() {
                Ok(format!(
                    "{}\n[wrong error {}] Error {} ({}): {}",
                    step.sql, code, err.code, err.sqlstate, err.message
                ))
            } else {
                Err(Error::new(
                    sealdb_errno::ERR_UNKNOWN_ERROR,
                    format!(
                        "expected error {code} for {}, got {} ({})",
                        step.sql, err.code, err.message
                    ),
                ))
            }
        }
        (Err(err), _) => {
            let mut msg = format!("Error {} ({}): {}", err.code, err.sqlstate, err.message);
            for (re, replacement) in &step.replace_regex {
                msg = re.replace_all(&msg, replacement.as_str()).into_owned();
            }
            Ok(format!("{}\n{}", step.sql, msg))
        }
    }
}

fn unified_diff(expected: &str, actual: &str, limit: usize) -> String {
    let exp: Vec<&str> = expected.lines().collect();
    let act: Vec<&str> = actual.lines().collect();
    let mut out = String::new();
    let total = exp.len().max(act.len());
    // Prefer showing the first differing window even when it starts past `limit`.
    let first_diff = (0..total).find(|&i| {
        exp.get(i).copied().unwrap_or("<missing>") != act.get(i).copied().unwrap_or("<missing>")
    });
    let start = first_diff.unwrap_or(0);
    let end = (start + limit).min(total);
    for i in start..end {
        let e = exp.get(i).copied().unwrap_or("<missing>");
        let a = act.get(i).copied().unwrap_or("<missing>");
        if e != a {
            out.push_str(&format!("@@ line {} @@\n- {e}\n+ {a}\n", i + 1));
        }
    }
    if total > end {
        out.push_str(&format!(
            "... diff truncated (exp={}, act={}, showed {start}..{end})\n",
            exp.len(),
            act.len()
        ));
    }
    if out.is_empty() {
        out.push_str("(no line diff; check trailing newline/whitespace)\n");
    }
    out
}

pub fn compare_suite(suite: &Suite, storage: Arc<dyn sealdb_kv::Storage>) -> Result<()> {
    let actual = run_suite(suite, storage)?;
    if let Ok(path) = std::env::var("SEALDB_ITEST_DUMP_ACTUAL") {
        let _ = fs::write(&path, &actual);
    }
    if !suite.result_path.is_file() {
        return Err(Error::new(
            sealdb_errno::ERR_UNKNOWN_ERROR,
            format!(
                "suite {} missing golden {} (record via project/scripts/record_tidb_itest.sh)",
                suite.name,
                suite.result_path.display()
            ),
        ));
    }
    // Some imported TiDB goldens contain byte-truncated prefix-index keys that
    // are not valid UTF-8; compare their lossy form.
    let expected = String::from_utf8_lossy(&fs::read(&suite.result_path).map_err(|e| {
        Error::new(
            sealdb_errno::ERR_UNKNOWN_ERROR,
            format!("{}: {e}", suite.result_path.display()),
        )
    })?)
    .into_owned();
    let expected_n = normalize(&expected);
    let actual_n = normalize(&actual);
    if actual_n != expected_n {
        // Triage aid: keep the full actual output next to the diff so a large
        // mismatch does not have to be reproduced statement by statement.
        if let Ok(path) = std::env::var("SEALDB_ITEST_DUMP_DIR") {
            let name = suite.name.replace('/', "__");
            let _ = fs::write(
                std::path::Path::new(&path).join(format!("{name}.actual")),
                &actual,
            );
        }
        let hint = if suite.owner_hint.is_empty() {
            String::new()
        } else {
            format!("\nowner_hint: {}\n", suite.owner_hint)
        };
        return Err(Error::new(
            sealdb_errno::ERR_UNKNOWN_ERROR,
            format!(
                "suite {} [{}|{}] result mismatch{hint}\n--- diff ---\n{}--- expected (head) ---\n{}--- actual (head) ---\n{}",
                suite.name,
                suite.wave,
                suite.status,
                unified_diff(&expected_n, &actual_n, 40),
                head_chars(&expected, 1200),
                head_chars(&actual, 1200),
            ),
        ));
    }
    Ok(())
}

fn head_chars(s: &str, n: usize) -> String {
    let mut it = s.chars();
    let head: String = it.by_ref().take(n).collect();
    if it.next().is_some() {
        format!("{head}\n...\n")
    } else {
        head
    }
}

pub fn record_suite(suite: &Suite, storage: Arc<dyn sealdb_kv::Storage>) -> Result<()> {
    if !env_flag("SEALDB_ITEST_ALLOW_SEALDB_RECORD") {
        return Err(Error::new(
            sealdb_errno::ERR_UNKNOWN_ERROR,
            "SealDB --record is forbidden for authoritative goldens; \
             use project/scripts/record_tidb_itest.sh, or set \
             SEALDB_ITEST_ALLOW_SEALDB_RECORD=1 for local/ experimental only",
        ));
    }
    if !suite.name.starts_with("local/") {
        return Err(Error::new(
            sealdb_errno::ERR_UNKNOWN_ERROR,
            format!(
                "refusing to record non-local suite {} from SealDB; use TiDB recorder",
                suite.name
            ),
        ));
    }
    let actual = run_suite(suite, storage)?;
    if let Some(parent) = suite.result_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| Error::new(sealdb_errno::ERR_UNKNOWN_ERROR, e.to_string()))?;
    }
    fs::write(&suite.result_path, actual)
        .map_err(|e| Error::new(sealdb_errno::ERR_UNKNOWN_ERROR, e.to_string()))
}

fn normalize(text: &str) -> String {
    let mut out = String::new();
    for line in text.replace("\r\n", "\n").lines() {
        out.push_str(&normalize_line(line));
        out.push('\n');
    }
    if out.is_empty() && !text.is_empty() {
        out.push('\n');
    }
    out
}

/// Gate B: strip unstable EXPLAIN operator id suffixes (`Projection_3` → `Projection`)
/// and normalize partition physical id lists.
fn normalize_line(line: &str) -> String {
    // `EXPLAIN FORMAT='tidb_json'` cells are multi-line JSON without tabs, but
    // they carry the same unstable operator ids (`"id": "TableReader_5"`) as
    // explain body rows.
    if line.contains("\"id\": \"") || line.contains("\"operatorInfo\": \"") {
        return strip_embedded_op_ids(line);
    }
    let Some((id, rest)) = line.split_once('\t') else {
        return line.to_string();
    };
    let Some((est, _)) = rest.split_once('\t') else {
        return line.to_string();
    };
    // Only rewrite explain/desc body rows (numeric estRows), plus the DML
    // roots that print `N/A` there (`Update_17 N/A root N/A`) — they carry the
    // same unstable plan ids.
    let dml_root = est == "N/A"
        && rest
            .split('\t')
            .nth(1)
            .is_some_and(|task| task == "root" || task.starts_with("cop"));
    if est.parse::<f64>().is_err() && !dml_root {
        return line.to_string();
    }
    let id = strip_explain_id_suffix(id);
    let rest = strip_embedded_op_ids(rest);
    let rest = normalize_partition_ids(&rest);
    format!("{id}\t{rest}")
}

fn strip_explain_id_suffix(id: &str) -> String {
    let mut name_start = 0;
    for (i, ch) in id.char_indices() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '(' || ch == ')' {
            name_start = i;
            break;
        }
        name_start = i + ch.len_utf8();
    }
    let (prefix, name) = id.split_at(name_start);
    // `TableReader_30(Build)` → strip `_30` before the role suffix.
    let (stem, role) = match name.find('(') {
        Some(i) => (&name[..i], &name[i..]),
        None => (name, ""),
    };
    let stem = stem
        .rsplit_once('_')
        .and_then(|(head, tail)| {
            if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
                Some(head)
            } else {
                None
            }
        })
        .unwrap_or(stem);
    format!("{prefix}{stem}{role}")
}

fn strip_embedded_op_ids(rest: &str) -> String {
    // `data:Selection_8` → `data:Selection`
    let mut out = String::new();
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if c == '_' {
            let mut digits = String::new();
            while let Some(d) = chars.peek().copied() {
                if d.is_ascii_digit() {
                    digits.push(d);
                    chars.next();
                } else {
                    break;
                }
            }
            if digits.is_empty() {
                continue;
            }
            // Keep `_digits` unless it looks like an operator id suffix
            // (followed by tab/end/comma/space or end of token).
            let next = chars.peek().copied();
            if next.is_none_or(|n| matches!(n, '\t' | ' ' | ',' | ')' | ']' | '"')) {
                out.pop(); // drop '_'
            // drop digits (already consumed)
            } else {
                out.push_str(&digits);
            }
        }
    }
    out
}

fn normalize_partition_ids(rest: &str) -> String {
    // `partition:[123, 456]` or `partition:p2` — keep named `pN`, scrub numeric lists.
    let mut out = String::new();
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if out.ends_with("partition:[") {
            for d in chars.by_ref() {
                if d == ']' {
                    out.push('…');
                    out.push(']');
                    break;
                }
            }
        }
    }
    out
}

/// Drop every non-system schema so a persistent TiKV cluster starts a run with
/// the empty catalog a fresh TiDB instance would have.
fn reset_tikv_schemas(storage: Arc<dyn sealdb_kv::Storage>) -> Result<()> {
    // A fresh TiDB instance has no accounts beyond root; DROP DATABASE leaves
    // the persisted privilege snapshot (users, grants, roles) behind, so clear
    // it too. Otherwise a prior run's `GRANT ALL ON *.*` leaks into the next
    // file on a shared TiKV cluster.
    {
        let mut txn = storage.begin()?;
        txn.delete(sealdb_privilege::PRIVILEGE_STORAGE_KEY)?;
        for (key, _) in txn.scan(
            sealdb_privilege::PRIVILEGE_KEY_PREFIX,
            &sealdb_privilege::privilege_scan_end(),
        )? {
            txn.delete(&key)?;
        }
        // Each suite starts on a fresh TiDB instance, which has no table
        // statistics. Clearing the persisted per-table stats keys (and the
        // legacy whole-snapshot key) drops stale rows from earlier runs whose
        // schemas no longer exist in the catalog.
        for (key, _) in txn.scan(
            sealdb_statistics::STATS_TABLE_KEY_PREFIX,
            &sealdb_statistics::stats_table_scan_end(),
        )? {
            txn.delete(&key)?;
        }
        txn.delete(sealdb_statistics::STATS_STORAGE_KEY)?;
        txn.commit()?;
    }
    let session = new_session(storage);
    // Direct DML against the grant tables (`INSERT INTO mysql.role_edges`,
    // `UPDATE mysql.user SET …`) also writes physical rows. Reads are served by
    // the privilege manager, but the physical PRIMARY KEYs survive DROP
    // DATABASE, so a second run on the same cluster would hit `1062 Duplicate
    // entry '%-r_1-%-u_1'` where a fresh TiDB instance starts empty.
    for table in [
        "user",
        "db",
        "tables_priv",
        "columns_priv",
        "global_priv",
        "global_grants",
        "password_history",
        "role_edges",
        "default_roles",
    ] {
        let _ = session.execute_stmt(&format!("DELETE FROM mysql.`{table}`"));
    }
    let listed = session
        .execute_stmt("SELECT SCHEMA_NAME FROM information_schema.schemata ORDER BY SCHEMA_NAME")?;
    for row in listed.rows {
        let Some(name) = row.first().map(|d| d.display()) else {
            continue;
        };
        if matches!(
            name.to_ascii_lowercase().as_str(),
            "information_schema" | "mysql" | "performance_schema" | "metrics_schema" | "sys"
        ) {
            continue;
        }
        let _ = session.execute_stmt(&format!("DROP DATABASE IF EXISTS `{name}`"));
    }
    Ok(())
}

fn run_backend(
    suites: &[Suite],
    backend: StoreBackend,
    opts: &RunOptions,
    record: bool,
) -> Result<(usize, usize, bool)> {
    let shared = match open_storage(backend, opts.pd.as_deref()) {
        Ok(storage) => storage,
        Err(err) if backend == StoreBackend::Tikv && !opts.require_tikv => {
            eprintln!("skip tikv integrationtest: {err}");
            return Ok((0, 0, true));
        }
        Err(err) => return Err(err),
    };
    let mut ran = 0;
    let mut skipped = 0;
    // Triage sweep (`SEALDB_ITEST_KEEP_GOING=1`): compare every suite and report
    // all mismatches instead of stopping at the first one.
    let keep_going = std::env::var("SEALDB_ITEST_KEEP_GOING").is_ok();
    let mut failures: Vec<String> = Vec::new();
    for suite in suites {
        if !suite_allowed(suite, opts) {
            skipped += 1;
            continue;
        }
        if backend == StoreBackend::Tikv && suite.skip_tikv {
            skipped += 1;
            continue;
        }
        // MemStorage snapshots clone the whole map, so keeping every earlier
        // suite's rows alive makes later suites quadratic. TiDB runs each test
        // file against a fresh instance, so the memory backend does the same;
        // TiKV keeps one persistent cluster, so it drops every earlier suite's
        // schema instead (an unfiltered `information_schema.views` query must
        // not see another file's leftovers).
        let storage = match backend {
            StoreBackend::Memory => open_storage(backend, opts.pd.as_deref())?,
            StoreBackend::Tikv => {
                reset_tikv_schemas(Arc::clone(&shared))?;
                Arc::clone(&shared)
            }
        };
        if record {
            record_suite(suite, Arc::clone(&storage))?;
        } else {
            if std::env::var("SEALDB_ITEST_PROGRESS").is_ok() {
                eprintln!("[itest] {} {} start", backend.as_str(), suite.name);
            }
            if keep_going {
                // A panic inside one suite must not abort the sweep: triage
                // wants the failure list for every suite, and the crashing
                // suite's name is only known here.
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    compare_suite(suite, Arc::clone(&storage))
                }));
                match outcome {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        eprintln!("{err}");
                        failures.push(format!("{}: {}", suite.name, err.message));
                    }
                    Err(payload) => {
                        let message = panic_message(&payload);
                        eprintln!("[1105] suite {} panicked: {message}", suite.name);
                        failures.push(format!("{}: panicked: {message}", suite.name));
                    }
                }
                ran += 1;
                continue;
            }
            compare_suite(suite, Arc::clone(&storage))?;
            if std::env::var("SEALDB_ITEST_PROGRESS").is_ok() {
                eprintln!("[itest] {} {} ok", backend.as_str(), suite.name);
            }
        }
        ran += 1;
    }
    if !failures.is_empty() {
        return Err(Error::new(
            sealdb_errno::ERR_UNKNOWN_ERROR,
            format!(
                "{} suite(s) failed on {}:\n{}",
                failures.len(),
                backend.as_str(),
                failures.join("\n")
            ),
        ));
    }
    Ok((ran, skipped, false))
}

/// Best-effort text of a caught panic payload.
fn panic_message(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        return (*message).to_string();
    }
    if let Some(message) = payload.downcast_ref::<String>() {
        return message.clone();
    }
    "<non-string panic payload>".to_string()
}

pub fn run_all(root: &Path, opts: &RunOptions) -> Result<RunReport> {
    fixtures::install_explain_hook();
    let suites = load_suites(root)?;
    let stores = if opts.stores.is_empty() {
        vec![StoreBackend::Memory, StoreBackend::Tikv]
    } else {
        opts.stores.clone()
    };
    let mut report = RunReport::default();
    let mut recorded = false;
    for backend in stores {
        let (ran, skipped, tikv_skipped) =
            run_backend(&suites, backend, opts, opts.record && !recorded)?;
        if opts.record && ran > 0 {
            recorded = true;
        }
        report.skipped_suites = skipped;
        match backend {
            StoreBackend::Memory => report.memory = ran,
            StoreBackend::Tikv => {
                report.tikv = ran;
                report.tikv_skipped = tikv_skipped;
            }
        }
    }
    if report.ran() == 0 && !report.tikv_skipped {
        return Err(Error::new(
            sealdb_errno::ERR_UNKNOWN_ERROR,
            format!(
                "no integrationtest suites matched (skipped={}); \
                 check manifest statuses / --status / --wave / -t filter",
                report.skipped_suites
            ),
        ));
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_error_and_sorted() {
        let steps = parse_test(
            "# comment\n-- error 1146\nSELECT * FROM missing.t;\n-- sorted_result\nSELECT 1 AS n;\n",
        )
        .unwrap();
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].expected_error, Some(1146));
        assert!(steps[1].sorted);
    }

    #[test]
    fn test_manifest_loaded() {
        let m = load_manifest(&manifest_path()).unwrap();
        assert!(
            m.len() > 100,
            "expected imported TiDB suites in manifest, got {}",
            m.len()
        );
        assert!(m.values().any(|s| s.status == "local"));
        assert!(m.values().any(|s| s.status == "green"));
    }

    /// Both CI gate tests run the whole suite; they share the tmp-dir meta, so
    /// they must not interleave, and the planner recurses deeper than libtest's
    /// 2 MiB thread stack allows.
    static GATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn run_gate(backend: StoreBackend) -> crate::RunReport {
        let _guard = GATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(move || {
                run_all(
                    &testdata_root(),
                    &RunOptions {
                        stores: vec![backend],
                        require_tikv: false,
                        statuses: Some(vec!["green".into(), "local".into()]),
                        ..RunOptions::default()
                    },
                )
                .unwrap()
            })
            .expect("spawn suite thread")
            .join()
            .expect("suite thread panicked")
    }

    #[test]
    fn test_ci_suites_memory() {
        // CI gate: only green + local (default allowlist).
        let report = run_gate(StoreBackend::Memory);
        assert!(report.memory > 0);
        assert_eq!(report.tikv, 0);
    }

    #[test]
    fn test_ci_suites_tikv() {
        let report = run_gate(StoreBackend::Tikv);
        if report.tikv_skipped {
            eprintln!("skip live tikv integrationtest (PD unreachable)");
            return;
        }
        assert!(report.tikv > 0);
    }
}
