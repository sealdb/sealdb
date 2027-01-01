use super::dialect::dialect;
use crate::ast::ddl::{
    AlterDatabaseStmt, AlterSequenceStmt, AlterTableSpec, AlterTableStmt, CheckDef, ColumnDef,
    ColumnDefault, ColumnPosition, CreateDatabaseStmt, CreateIndexStmt, CreateSequenceStmt,
    CreateTableStmt, CreateViewStmt, DropDatabaseStmt, DropIndexStmt, DropSequenceStmt,
    DropTableStmt, ForeignKeyDef, GeneratedColumn, IndexDef, IndexPart, IndexUpdate, ListInEntry,
    ListLiteral, PartitionDef, PartitionOption, PartitionType, SequenceOptionSet, TableName,
    TruncateTableStmt, TtlInfo,
};
use crate::ast::dml::{
    Assignment, ByItem, CommonTableExpression, CteMaterialize, DeleteStmt, InsertStmt, Join,
    JoinType, LoadDataStmt, ResultSetNode, SelectField, SelectLock, SelectLockWait, SelectStmt,
    SetOprStmt, SetOprType, UpdateStmt, WithClause,
};
use crate::ast::expressions::{
    BetweenExpr, BinaryOpExpr, CaseExpr, ExistsExpr, ExprNode, FuncCallExpr, FuncCastExpr,
    InListExpr, InSubqueryExpr, IsNullExpr, PatternLikeExpr, QuantifiedCmpExpr, ScalarSubqueryExpr,
    UnaryOpExpr, ValueExpr, WindowFrameBound, WindowFrameSpec, WindowFrameUnits, WindowFuncExpr,
    WindowSpec,
};
use crate::ast::internal;
use crate::ast::misc::{
    AddQueryWatchStmt, AddStatsExtendedStmt, AdminReloadStatsExtendedStmt, AlterInstanceStmt,
    AlterPlacementPolicyStmt, AlterResourceGroupStmt, AlterUserStmt, AnalyzeTableStmt, BRIEStmt,
    BeginStmt, BinlogStmt, CalibrateResourceStmt, ChangeStmt, CleanupTableLockStmt, CommitStmt,
    CompactTableStmt, CreateBindingStmt, CreatePlacementPolicyStmt, CreateResourceGroupStmt,
    CreateRoleStmt, CreateUserStmt, DeallocateStmt, DistributeTableStmt, DoStmt, DropBindingStmt,
    DropPlacementPolicyStmt, DropQueryWatchStmt, DropResourceGroupStmt, DropRoleStmt,
    DropStatsExtendedStmt, DropStatsStmt, DropUserStmt, ExecuteStmt, FlashBackDatabaseStmt,
    FlashBackTableStmt, FlashBackToTimestampStmt, FlushStmt, FlushStmtType, GrantLevel,
    GrantLevelType, GrantRoleStmt, GrantStmt, ImportIntoStmt, IsolationLevel, KillStmt,
    LoadStatsStmt, LockStatsStmt, LockTablesStmt, OptimizeTableStmt, PasswordExpireOption,
    PlanReplayerStmt, PrepareStmt, PrivElem, PrivilegeType, RecommendIndexStmt, RecoverTableStmt,
    ReleaseSavepointStmt, RenameUserStmt, RepairTableStmt, RequireClause, RevokeRoleStmt,
    RevokeStmt, RollbackStmt, SavepointStmt, SetAssignment, SetBindingStmt, SetCharacterSetStmt,
    SetDefaultRoleStmt, SetPwdStmt, SetResourceGroupStmt, SetRoleKind, SetRoleStmt, SetStmt,
    SetTxnStmt, SetVarScope, ShowStmt, ShowStmtKind, ShowVarFilter, ShowVarScope, ShutdownStmt,
    SplitRegionStmt, TableLockItem, TableLockType, TraceStmt, UnlockStatsStmt, UseStmt,
    UserIdentity, UserSpec, UserToUser,
};
use crate::ast::{ExplainFormat, ExplainStmt, Node, Statement, StmtNode};
use crate::opcode::Op;

use std::cell::{Cell, RefCell};

/// Target of an `ADMIN RELOAD` statement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdminReloadKind {
    /// `ADMIN RELOAD OPT_RULE_BLACKLIST`
    OptRuleBlacklist,
    /// `ADMIN RELOAD EXPR_PUSHDOWN_BLACKLIST`
    ExprPushdownBlacklist,
    /// `ADMIN RELOAD BINDINGS` and any other target.
    Other,
}

/// Operation named by an `ADMIN` command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminOp {
    /// `ADMIN SET BDR ROLE <role>`
    SetBdr(String),
    /// `ADMIN UNSET BDR ROLE`
    UnsetBdr,
    /// `ADMIN SHOW BDR ROLE`
    ShowBdr,
    /// `ADMIN RECOVER INDEX <table> <index>`: re-add missing index entries.
    RecoverIndex { table: TableName, index: String },
    /// `ADMIN CHECK TABLE <table>[, …]`: consistency check (no result rows).
    CheckTable { tables: Vec<TableName> },
    /// `ADMIN CHECK INDEX <table> <index> [(lo, hi), …]`: a ranged check
    /// reports the covered rows.
    CheckIndex {
        table: TableName,
        index: String,
        ranges: Vec<(i64, i64)>,
    },
    /// `ADMIN CHECKSUM TABLE <table>[, …]`.
    ChecksumTable { tables: Vec<TableName> },
    /// `ADMIN RELOAD STATS_EXTENDED`: gated by `tidb_enable_extended_stats`.
    ReloadStatsExtended,
    /// `ADMIN FLUSH SESSION PLAN_CACHE`: clear this session's plan cache (a
    /// warning when `tidb_enable_prepared_plan_cache` is off).
    FlushSessionPlanCache,
    /// `ADMIN FLUSH GLOBAL PLAN_CACHE`: TiDB only reports the unsupported
    /// global scope (Error 1105).
    FlushGlobalPlanCache,
    /// Any other `ADMIN` command (SUPER-gated no-op until implemented).
    Other,
}

/// Explicit per-parse state for the SQL bridge. Rewrite passes that need to
/// hand extra information to lowering record it here instead of mutating
/// process-wide thread-local slots, so concurrent parses cannot observe each
/// other's pending options, projection text, or ADMIN operations.
#[derive(Default)]
pub struct ParseContext {
    allow_array_cast: Cell<bool>,
    /// Session `sql_mode` flags consulted while lowering.
    high_not_precedence: Cell<bool>,
    oracle_mode: Cell<bool>,
    no_zero_date: Cell<bool>,
    no_zero_in_date: Cell<bool>,
    /// Client charset used to decode the statement text before lowering.
    client_charset: RefCell<Option<String>>,
    /// Per-parse switches for binding grammar / verbatim `IN (x)`.
    allow_derived_without_alias: Cell<bool>,
    preserve_in_list: Cell<bool>,
    derived_update_aliases: RefCell<Vec<String>>,
    pending_shard_row_id_bits: Cell<Option<u32>>,
    pending_pre_split_regions: Cell<Option<u32>>,
    pending_auto_id_cache: RefCell<Option<String>>,
    pending_auto_random_base: Cell<Option<i64>>,
    pending_show_open_tables: RefCell<Option<Option<String>>>,
    pending_partial_index_predicates: RefCell<Vec<(String, String)>>,
    pending_group_by_order: Cell<bool>,
    pending_admin_reload: Cell<Option<AdminReloadKind>>,
    pending_admin_op: RefCell<Option<AdminOp>>,
    pending_drop_global_temp: RefCell<Vec<bool>>,
    projection_text_source: RefCell<Option<String>>,
    pending_show_next_row_id: RefCell<Option<TableName>>,
    /// Number of `TableVersion::TimestampAsOf` clauses recorded by
    /// `rewrite_as_of_timestamp`. Lowering consumes one per table factor and
    /// rejects a version clause the rewrite did not produce.
    pending_as_of_count: Cell<usize>,
    oracle_dup_derived: RefCell<Vec<String>>,
    oracle_dup_counter: RefCell<HashMap<String, usize>>,
}

impl ParseContext {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse `sql` while taking `SelectField::orig_text` (projection naming)
    /// from `name_sql` instead of the parsed SQL.
    pub fn set_projection_text_source(&self, name_sql: &str) {
        *self.projection_text_source.borrow_mut() = Some(name_sql.to_string());
    }

    /// Configure `HIGH_NOT_PRECEDENCE` (`NOT` binds tighter than `BETWEEN`).
    pub fn set_high_not_precedence(&self, on: bool) {
        self.high_not_precedence.set(on);
    }

    /// Configure TiDB `sql_mode = 'ORACLE'` derived-table alias handling.
    pub fn set_oracle_mode(&self, on: bool) {
        self.oracle_mode.set(on);
    }

    /// Configure `NO_ZERO_DATE` / `NO_ZERO_IN_DATE` literal validation.
    pub fn set_zero_date_modes(&self, no_zero_date: bool, no_zero_in_date: bool) {
        self.no_zero_date.set(no_zero_date);
        self.no_zero_in_date.set(no_zero_in_date);
    }

    /// Configure `character_set_client` used to decode the statement text.
    pub fn set_client_charset(&self, charset: &str) {
        *self.client_charset.borrow_mut() = Some(charset.to_string());
    }

    /// Accept derived tables without an alias (binding grammar).
    pub fn set_allow_derived_without_alias(&self, on: bool) {
        self.allow_derived_without_alias.set(on);
    }

    /// Keep one-element `IN` lists as written (binding/display grammar).
    pub fn set_preserve_in_list(&self, on: bool) {
        self.preserve_in_list.set(on);
    }

    /// Which `ADMIN RELOAD` target the last parsed statement named, if any.
    pub fn take_admin_reload(&self) -> Option<AdminReloadKind> {
        self.pending_admin_reload.replace(None)
    }

    /// Whether the last parsed statement was an `ADMIN` command (the session
    /// checks SUPER before consuming the operation).
    pub fn peek_admin_op(&self) -> bool {
        self.pending_admin_op.borrow().is_some()
    }

    /// Take the `ADMIN` operation captured for the current statement.
    pub fn take_admin_op(&self) -> Option<AdminOp> {
        self.pending_admin_op.borrow_mut().take()
    }

    /// Whether the last parsed statement carried `GROUP BY expr ASC|DESC`.
    pub fn take_group_by_order_seen(&self) -> bool {
        self.pending_group_by_order.replace(false)
    }

    /// Clear per-statement slots at the start of a parse. The caller-supplied
    /// projection text source is preserved.
    fn reset_pending(&self) {
        self.pending_shard_row_id_bits.set(None);
        self.pending_pre_split_regions.set(None);
        *self.pending_auto_id_cache.borrow_mut() = None;
        self.pending_auto_random_base.set(None);
        *self.pending_show_open_tables.borrow_mut() = None;
        self.pending_partial_index_predicates.borrow_mut().clear();
        self.pending_group_by_order.set(false);
        *self.pending_show_next_row_id.borrow_mut() = None;
        self.pending_as_of_count.set(0);
        self.pending_admin_reload.set(None);
        self.pending_admin_op.borrow_mut().take();
        self.pending_drop_global_temp.borrow_mut().clear();
        self.derived_update_aliases.borrow_mut().clear();
        self.oracle_dup_derived.borrow_mut().clear();
        self.oracle_dup_counter.borrow_mut().clear();
    }
}

/// Take the predicate recorded for `name` (case-insensitive).
fn take_partial_index_predicate(name: &str, ctx: &ParseContext) -> Option<String> {
    let mut pending = ctx.pending_partial_index_predicates.borrow_mut();
    let pos = pending
        .iter()
        .position(|(index, _)| index.eq_ignore_ascii_case(name))?;
    let raw = pending.remove(pos).1;
    drop(pending);
    Some(partial_index_predicate_text(&raw))
}

/// TiDB stores a partial-index predicate as an expression and restores it
/// with back-quoted column names (and `_utf8mb4` string introducers), so keep
/// that canonical text in `IndexInfo.WhereClause`.
fn partial_index_predicate_text(raw: &str) -> String {
    parse_expr(raw)
        .map(|expr| expr.restore_string_generated())
        .unwrap_or_else(|_| raw.trim().to_string())
}

/// Column options such as `AUTO_INCREMENT` survive as dialect-specific tokens;
/// TiDB refuses them in `MODIFY`/`CHANGE COLUMN`.
fn column_options_set_auto_increment(options: &[sqlparser::ast::ColumnOption]) -> bool {
    options.iter().any(|opt| match opt {
        sqlparser::ast::ColumnOption::DialectSpecific(tokens) => tokens
            .iter()
            .any(|token| token.to_string().eq_ignore_ascii_case("AUTO_INCREMENT")),
        _ => false,
    })
}

/// Take the TiDB table options seen by the last option-stripping pass.
fn take_tidb_table_options(
    ctx: &ParseContext,
) -> (Option<u32>, Option<u32>, Option<String>, Option<i64>) {
    (
        ctx.pending_shard_row_id_bits.replace(None),
        ctx.pending_pre_split_regions.replace(None),
        ctx.pending_auto_id_cache.borrow_mut().take(),
        ctx.pending_auto_random_base.replace(None),
    )
}

use sealdb_errno::{
    ERR_BAD_FIELD, ERR_COLLATION_CHARSET_MISMATCH, ERR_CONFLICTING_DECLARATIONS,
    ERR_CTE_RECURSIVE_REQUIRES_NONRECURSIVE_FIRST, ERR_DUP_FIELDNAME, ERR_ILLEGAL_VALUE_FOR_TYPE,
    ERR_INCORRECT_USAGE, ERR_INVALID_DEFAULT, ERR_INVALID_LATERAL_JOIN, ERR_M_BIGGER_THAN_D,
    ERR_OPERAND_COLUMNS, ERR_PARSE_ERROR, ERR_PRIMARY_KEY_ON_EXPR_COLUMN,
    ERR_TABLE_MUST_HAVE_COLUMNS, ERR_TABLE_OPTION_INSERT_METHOD_UNSUPPORTED,
    ERR_TABLE_OPTION_UNION_UNSUPPORTED, ERR_TOO_BIG_PRECISION, ERR_TTL_MULTI_SCHEMA_CHANGE,
    ERR_TTL_NO_CONFIG, ERR_TTL_TEMPORARY_TABLE, ERR_UNKNOWN_CHARACTER_SET, ERR_UNKNOWN_ERROR,
    ERR_UNKNOWN_FUNCTION, ERR_UNSUPPORTED, ERR_UNSUPPORTED_DDL_OPERATION, Error, Result,
};
use sealdb_types::{Datum, parse_date_literal, parse_time_literal, parse_timestamp_literal};
use sqlparser::ast::{
    Action, AlterColumnOperation, AlterTableOperation, AnalyzeFormat, AnalyzeFormatKind,
    AssignmentTarget, BinaryOperator, ContextModifier, CreateTable, CreateTableLikeKind,
    CreateView, CreateViewAlgorithm, CreateViewSecurity, Cte, CteAsMaterialized, DataType, Delete,
    Distinct as SqlDistinct, DuplicateTreatment, Expr, FlushType, FromTable, Function, FunctionArg,
    FunctionArgExpr, FunctionArgumentClause, FunctionArguments, Grant, GrantObjects, GranteeName,
    GroupByExpr, Interval, JoinConstraint, JoinOperator, KillType, LimitClause, LockClause,
    LockTableType as SqlLockTableType, LockType, MySQLColumnPosition, NamedWindowDefinition,
    NamedWindowExpr, NonBlock, NullTreatment, ObjectName, ObjectType, OnInsert, OrderByExpr,
    OrderByKind, OrderBySort, Privileges, Query, RenameTable as SqlRenameTable,
    RenameTableNameKind, Revoke, SchemaName, SelectItem, Set, SetExpr, SetOperator, SetQuantifier,
    ShowCreateObject, ShowStatementFilter, ShowStatementFilterPosition, ShowStatementOptions,
    Statement as SqlStatement, TableConstraint, TableFactor, TableObject, TableWithJoins,
    TransactionAccessMode, TransactionIsolationLevel, TransactionMode, TypedString, UnaryOperator,
    Update, Use, Value, Values, WindowFrameBound as SqlWindowFrameBound,
    WindowFrameUnits as SqlWindowFrameUnits, WindowType, With,
};
use sqlparser::parser::Parser;
use std::collections::HashMap;

fn collect_derived_aliases(from: &[TableWithJoins], counts: &mut HashMap<String, usize>) {
    for twj in from {
        collect_factor_aliases(&twj.relation, counts);
        for join in &twj.joins {
            collect_factor_aliases(&join.relation, counts);
        }
    }
}

fn collect_factor_aliases(factor: &TableFactor, counts: &mut HashMap<String, usize>) {
    match factor {
        TableFactor::Derived {
            alias: Some(alias), ..
        } => {
            let name = alias.name.value.trim();
            if !name.is_empty() {
                *counts.entry(name.to_ascii_lowercase()).or_insert(0) += 1;
            }
        }
        TableFactor::NestedJoin {
            table_with_joins, ..
        } => collect_derived_aliases(std::slice::from_ref(table_with_joins.as_ref()), counts),
        _ => {}
    }
}

/// TiDB's MySQL-compatible syntax error prefix.
const SYNTAX_ERROR_PREFIX: &str = "You have an error in your SQL syntax; check the manual that \
     corresponds to your TiDB version for the right syntax to use";

/// Translate a sqlparser failure into the TiDB-shaped syntax error
/// (`line %d column %d near "%s"`).
///
/// TiDB's lexer treats a digit-led word such as `0when` as a single
/// identifier, so `THEN 0when (c0 > 0) THEN …` parses as a function call and
/// the error surfaces at the token after the call. sqlparser instead splits
/// the word and reports the identifier part, so when the reported token is
/// the letter tail of such a word, advance past the call before reporting.
fn tidb_parse_error(sql: &str, e: &sqlparser::parser::ParserError) -> Error {
    let text = e.to_string();
    if let Some(found) = parser_error_found_token(&text)
        && let Some(pos) = tidb_error_after_digit_led_call(sql, &found)
    {
        return tidb_syntax_error_at(sql, pos);
    }
    // `DROP FOREIGN KEY if exists …`: sqlparser accepts `if` as the constraint
    // name and trips over `exists`, while TiDB rejects the keyword `if` it
    // cannot use as a name.
    if text.contains("an object type after CREATE")
        && let Some(offset) = parser_error_offset(sql, &text)
    {
        return tidb_syntax_error_at(sql, offset);
    }
    if let Some(found) = parser_error_found_token(&text)
        && found.eq_ignore_ascii_case("exists")
        && let Some(offset) = parser_error_offset(sql, &text)
        && let Some(keyword) = previous_word_start(sql, offset)
        && keyword_word(sql, keyword).is_some_and(|word| word.eq_ignore_ascii_case("if"))
    {
        return tidb_syntax_error_at(sql, keyword);
    }
    if text.contains("number too large to fit in target type")
        && let Some((start, _len)) = first_overflowing_integer(sql)
    {
        return tidb_syntax_error_at(sql, start);
    }
    if text.contains("Unterminated string literal")
        && let Some(start) = unclosed_string_start(sql)
    {
        let col = sql.len().saturating_sub(1);
        return tidb_syntax_error_span(sql, start, col);
    }
    if text.contains("at Line: ")
        && let Some(offset) = parser_error_offset(sql, &text)
    {
        return tidb_syntax_error_at(sql, offset);
    }
    Error::new(
        ERR_PARSE_ERROR,
        format!("You have an error in your SQL syntax: {text}"),
    )
}

/// First decimal integer literal in `sql` that overflows a 64-bit unsigned
/// integer, as `(byte offset, byte length)`.
fn first_overflowing_integer(sql: &str) -> Option<(usize, usize)> {
    let bytes = sql.as_bytes();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b.is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let prev_ident =
                start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_');
            if !prev_ident && sql[start..i].parse::<u64>().is_err() {
                return Some((start, i - start));
            }
            continue;
        }
        i += 1;
    }
    None
}

/// Byte offset of the quote opening an unterminated string literal.
fn unclosed_string_start(sql: &str) -> Option<usize> {
    let bytes = sql.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if matches!(b, b'\'' | b'"' | b'`') {
            let quote = b;
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && quote != b'`' {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            if i >= bytes.len() && bytes.get(i.saturating_sub(1)) != Some(&quote) {
                return Some(start);
            }
            continue;
        }
        i += 1;
    }
    None
}

fn tidb_syntax_error_span(sql: &str, near_start: usize, col_index: usize) -> Error {
    let before = &sql[..col_index];
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let column = col_index - line_start + 1 + usize::from(line > 1);
    let near = &sql[near_start..];
    Error::new(
        ERR_PARSE_ERROR,
        format!("{SYNTAX_ERROR_PREFIX} line {line} column {column} near \"{near}\" "),
    )
}

/// Byte offset of sqlparser's `at Line: L, Column: C` (1-based) position.
fn parser_error_offset(sql: &str, text: &str) -> Option<usize> {
    let (_, position) = text.rsplit_once("at Line: ")?;
    let (line, column) = position.split_once(',')?;
    let line: usize = line.trim().parse().ok()?;
    let column: usize = column.trim().strip_prefix("Column: ")?.parse().ok()?;
    let mut current_line = 1usize;
    let mut line_start = 0usize;
    for (i, ch) in sql.char_indices() {
        if current_line == line {
            break;
        }
        if ch == '\n' {
            current_line += 1;
            line_start = i + 1;
        }
    }
    if current_line != line {
        return None;
    }
    let offset = column.checked_sub(1)?;
    sql[line_start..]
        .char_indices()
        .nth(offset)
        .map(|(i, _)| line_start + i)
}

/// The identifier word starting at `start`.
fn keyword_word(sql: &str, start: usize) -> Option<&str> {
    let len = sql[start..]
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    (len > 0).then(|| &sql[start..start + len])
}

/// Start offset of the word that ends just before `offset` (skipping blanks).
fn previous_word_start(sql: &str, offset: usize) -> Option<usize> {
    let bytes = sql.as_bytes();
    let mut end = offset;
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        start -= 1;
    }
    (start < end).then_some(start)
}

/// The token sqlparser reported after `found:` (`… found: when at Line: …`).
fn parser_error_found_token(text: &str) -> Option<String> {
    let found = text.split_once("found: ")?.1;
    let found = found
        .split_once(" at Line: ")
        .map_or(found, |(token, _)| token);
    let token = found.trim().trim_matches(|c| c == '\'' || c == '"');
    (!token.is_empty()).then(|| token.to_string())
}

/// Offset of the token TiDB would reject after treating a digit-led word as an
/// identifier (a function call when followed by a parenthesised list).
fn tidb_error_after_digit_led_call(sql: &str, found: &str) -> Option<usize> {
    let bytes = sql.as_bytes();
    let lower_found = found.to_ascii_lowercase();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' | b'`' => {
                let quote = bytes[i];
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                i += 1;
                continue;
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i += 2;
                continue;
            }
            _ => {}
        }
        if !(bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
            i += 1;
            continue;
        }
        let word_start = i;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
            i += 1;
        }
        let word = &sql[word_start..i];
        if !word.starts_with(|c: char| c.is_ascii_digit())
            || !word.chars().any(|c| c.is_ascii_alphabetic())
            || word.len() <= lower_found.len()
        {
            continue;
        }
        let lower = word.to_ascii_lowercase();
        if !lower.ends_with(&lower_found) {
            continue;
        }
        let split = word.len() - lower_found.len();
        if split == 0 || !word.as_bytes()[split - 1].is_ascii_digit() {
            continue;
        }
        // TiDB parses `0when (...)` as a call; the next token is the error.
        let mut pos = i;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos < bytes.len() && bytes[pos] == b'(' {
            let close = matching_paren(bytes, pos)?;
            pos = close + 1;
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
        }
        return (pos < bytes.len()).then_some(pos);
    }
    None
}

/// TiDB `ErrParse` message for the token starting at `pos`: the reported
/// column is the position just past that token, and `near` is the rest of the
/// statement from the token.
/// sqlparser's MySQL dialect has no `USE|FORCE|IGNORE INDEX FOR JOIN|ORDER BY|GROUP BY`;
/// drop the `FOR …` scope so the hint lowers through the ordinary index hint AST.
fn rewrite_index_hint_for(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0usize;
    while i < bytes.len() {
        for kw in ["USE", "FORCE", "IGNORE"] {
            if keyword_at(bytes, i, kw) {
                let after = skip_ws(bytes, i + kw.len());
                if keyword_at(bytes, after, "INDEX") {
                    let after_index = after + "INDEX".len();
                    let after_ws = skip_ws(bytes, after_index);
                    if keyword_at(bytes, after_ws, "FOR") {
                        let after_for = skip_ws(bytes, after_ws + "FOR".len());
                        let end = if keyword_at(bytes, after_for, "JOIN") {
                            Some(after_for + "JOIN".len())
                        } else if keyword_at(bytes, after_for, "ORDER") {
                            let b = skip_ws(bytes, after_for + "ORDER".len());
                            keyword_at(bytes, b, "BY").then_some(b + 2)
                        } else if keyword_at(bytes, after_for, "GROUP") {
                            let b = skip_ws(bytes, after_for + "GROUP".len());
                            keyword_at(bytes, b, "BY").then_some(b + 2)
                        } else {
                            None
                        };
                        if let Some(end) = end {
                            out.push_str(&sql[i..after_index]);
                            out.push(' ');
                            i = end;
                            break;
                        }
                    }
                }
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

/// MySQL/TiDB `\N` (outside strings) is the NULL literal; sqlparser rejects it.
fn rewrite_backslash_null(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if matches!(b, b'\'' | b'"' | b'`') {
            let quote = b;
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            while i < bytes.len() {
                let ch = sql[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                if b'\\' == bytes[i - 1] && quote != b'`' {
                    if let Some(ch) = sql[i..].chars().next() {
                        out.push(ch);
                        i += ch.len_utf8();
                    }
                } else if bytes[i - 1] == quote {
                    break;
                }
            }
            continue;
        }
        if b == b'\\'
            && bytes.get(i + 1).is_some_and(|c| *c == b'N' || *c == b'n')
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
            && bytes
                .get(i + 2)
                .is_none_or(|c| !(c.is_ascii_alphanumeric() || *c == b'_'))
        {
            out.push_str("NULL");
            i += 2;
            continue;
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

fn tidb_syntax_error_at(sql: &str, pos: usize) -> Error {
    let before = &sql[..pos];
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let token_len = sql[pos..]
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count()
        .max(1);
    // TiDB's reader resets `Col` to 0 on a newline and then increments for the
    // newline itself, so every line after the first reports one extra column.
    let column = pos - line_start + token_len + usize::from(line > 1);
    let near = &sql[pos..];
    Error::new(
        ERR_PARSE_ERROR,
        format!("{SYNTAX_ERROR_PREFIX} line {line} column {column} near \"{near}\" "),
    )
}

/// TiDB `TABLESAMPLE`:
/// sqlparser only knows `BERNOULLI` / `ROW` / `SYSTEM` / `BLOCK` with a
/// quantity, not `REGIONS()`, and rejects empty `()`. Rewrite every clause
/// into a canonical `TABLESAMPLE ROW(<marker> ROWS)` where `0` marks
/// `REGIONS()` and `1` marks any other (unsupported) method.
fn rewrite_tablesample(sql: &str) -> String {
    const KEYWORD: &str = "TABLESAMPLE";
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            if b == b'\\' && q != b'`' {
                if let Some(ch) = sql[i..].chars().next() {
                    out.push(ch);
                    i += ch.len_utf8();
                }
            } else if b == q {
                quote = None;
            }
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if keyword_at(bytes, i, KEYWORD) {
            let after = skip_ws(bytes, i + KEYWORD.len());
            let mut regions = false;
            let mut end = after;
            if keyword_at(bytes, after, "REGIONS") {
                let k = skip_ws(bytes, after + "REGIONS".len());
                if k < bytes.len() && bytes[k] == b'(' {
                    let m = skip_ws(bytes, k + 1);
                    if m < bytes.len() && bytes[m] == b')' {
                        regions = true;
                        end = m + 1;
                    }
                }
            }
            if !regions {
                let mut k = after;
                if k < bytes.len() && (bytes[k].is_ascii_alphabetic() || bytes[k] == b'_') {
                    k += 1;
                    while k < bytes.len() && is_ident_byte(bytes[k]) {
                        k += 1;
                    }
                }
                k = skip_ws(bytes, k);
                if k < bytes.len()
                    && bytes[k] == b'('
                    && let Some(close) = matching_paren(bytes, k)
                {
                    k = close + 1;
                }
                end = k;
            }
            out.push_str(if regions {
                "TABLESAMPLE ROW(0 ROWS)"
            } else {
                "TABLESAMPLE ROW(1 ROWS)"
            });
            i = end;
            continue;
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Insert the default single-space trim pattern for `TRIM([dir] FROM str)`.
fn rewrite_trim_missing_pattern(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 16);
    let mut i = 0usize;
    while i < bytes.len() {
        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            let quote = bytes[i];
            out.push(quote as char);
            i += 1;
            while i < bytes.len() {
                let ch = sql[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                if ch == '\\' && quote != b'`' && i < bytes.len() {
                    i = push_sql_char(&mut out, sql, i);
                } else if ch as u32 == u32::from(quote) {
                    if i < bytes.len() && bytes[i] == quote {
                        i = push_sql_char(&mut out, sql, i);
                    } else {
                        break;
                    }
                }
            }
            continue;
        }
        if keyword_at(bytes, i, "TRIM") {
            let mut j = skip_ws(bytes, i + 4);
            if j < bytes.len() && bytes[j] == b'(' {
                let open = j;
                j = skip_ws(bytes, j + 1);
                let mut after_dir = j;
                for dir in ["LEADING", "TRAILING", "BOTH"] {
                    if keyword_at(bytes, j, dir) {
                        after_dir = skip_ws(bytes, j + dir.len());
                        break;
                    }
                }
                if keyword_at(bytes, after_dir, "FROM") {
                    out.push_str(&sql[i..after_dir]);
                    out.push_str("' ' ");
                    i = after_dir;
                    continue;
                }
                let _ = open;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn parse_sql(sql: &str) -> Result<Vec<Statement>> {
    let ctx = ParseContext::new();
    parse_sql_with_context(sql, &ctx)
}

pub fn parse_sql_with_context(sql: &str, ctx: &ParseContext) -> Result<Vec<Statement>> {
    ctx.reset_pending();
    // TiDB decodes identifiers and string literals from `character_set_client`
    // into UTF-8 before lowering (`convert2System` / `convert2Connection`). The
    // session installs the client charset around parsing; UTF-8 (the default)
    // leaves the text untouched.
    let decoded_sql;
    let sql = match ctx.client_charset.borrow().clone() {
        Some(charset) if !crate::charset::is_utf8_charset(&charset) => {
            decoded_sql = crate::charset::decode_charset(&charset, sql.as_bytes());
            decoded_sql.as_str()
        }
        _ => sql,
    };
    // Capture before rewrite so projection names keep TiDB `field.Text()` spelling
    // (spaces around unary ops, `!` not `__sealdb_bang`, etc.). An outer
    // `with_projection_text_source` overrides it for parameterized EXECUTE
    // (TiDB names keep the prepared template's `?` markers).
    let name_sql = ctx
        .projection_text_source
        .borrow()
        .clone()
        .unwrap_or_else(|| sql.to_string());
    let projection_texts = capture_select_projections(&name_sql);
    // AU-008: the bridge's internal synthetic functions are not part of the
    // SQL function namespace; reject direct calls on the original text before
    // the rewrites below inject those markers.
    reject_internal_function_calls(sql)?;
    // `DESCRIBE tbl <literal|garbage>` must be rejected on the original text:
    // the `SHOW COLUMNS` rewrite below would otherwise consume the token.
    reject_describe_column_syntax(sql)?;
    reject_overflow_limit_offset(sql)?;
    // TiDB only accepts `CLUSTERED`/`NONCLUSTERED` on a PRIMARY KEY; on an
    // inline column suffix it is a syntax error while a secondary index gets
    // 8200. Validate on the original text so the reported position matches.
    validate_create_table_clustered_suffix(sql)?;
    reject_dot_numeric_alias_trailing(sql)?;
    let (rewritten, pessimistic_flags) = rewrite_begin_pessimistic(sql);
    // MySQL/TiDB allow identifiers that begin with digits (`1e`, `99e`);
    // sqlparser mis-tokenizes a trailing `e` as the start of an exponent. Quote
    // such tokens as identifiers before parsing.
    let rewritten = rewrite_numeric_prefixed_identifiers(&rewritten);
    let rewritten = quote_definer_accounts(&rewritten);
    // MySQL `SET @v := expr`: sqlparser's SET grammar only knows `=` / `TO`.
    let rewritten = rewrite_set_assign_operator(&rewritten);
    // TiDB `/*T![clustered_index] clustered */` → keyword before MySQL version
    // comments are expanded (the "T" comment is otherwise an ordinary comment).
    let rewritten = rewrite_tidb_clustered_comment(&rewritten);
    let rewritten = rewrite_tidb_global_index_comment(&rewritten);
    let rewritten = rewrite_tidb_affinity_comment(&rewritten);
    // Expand MySQL `/*!50100 ... */` version comments so PARTITION/options parse.
    let rewritten = rewrite_mysql_version_comments(&rewritten);
    // TiDB `int1`…`int4` type aliases: sqlparser only knows the canonical names,
    // and a Custom type cannot take `UNSIGNED`.
    let rewritten = rewrite_integer_type_aliases(&rewritten);
    let rewritten = rewrite_unsigned_int_type(&rewritten);
    // MySQL `NATIONAL CHAR` / `NATIONAL VARCHAR`: no such type in sqlparser.
    let rewritten = rewrite_national_types(&rewritten);
    // MySQL `ZEROFILL` is not in sqlparser; rewrite to UNSIGNED + marker comment
    // so DDL can set the zerofill flag (EXCHANGE 1736).
    let rewritten = rewrite_zerofill(&rewritten);
    // MySQL `VARCHAR(10) BINARY`: the column attribute sets the charset's
    // `_bin` collation; sqlparser has no such option, so carry it in a marker.
    let rewritten = rewrite_binary_column_attribute(&rewritten);
    // TiDB `REAL(M,D)` is `DOUBLE(M,D)`; sqlparser's `REAL` takes no precision.
    let rewritten = rewrite_real_type_precision(&rewritten);
    // MySQL binary literal `0b101`: sqlparser only knows `0x…`, so spell the
    // bit string as the equivalent hex byte literal.
    let rewritten = rewrite_mysql_bit_literals(&rewritten);
    // MySQL column `CHARSET gbk`: sqlparser's column option is `CHARACTER SET`.
    let rewritten = rewrite_mysql_column_charset(&rewritten);
    // `CHARSET(expr)` is a reserved keyword in sqlparser, so spell the function
    // with an internal marker name.
    let rewritten = rewrite_charset_function(&rewritten);
    // MySQL `CHAR(expr USING cs)`: move the charset into a marker argument.
    let rewritten = rewrite_char_using_charset(&rewritten);
    // MySQL `expr MOD expr` operator (sqlparser only knows the function form).
    let rewritten = rewrite_mod_operator(&rewritten);
    // MySQL `INTERVAL(N, ...)` function: sqlparser read it as a keyword.
    let rewritten = rewrite_interval_function(&rewritten);
    // Validate temporal function fractional precision arguments on the
    // original text so the TiDB parse-error column matches.
    validate_temporal_precision_calls(&rewritten)?;
    // TiDB `db.table.column` column names in CREATE TABLE / ALTER … MODIFY.
    let rewritten = rewrite_qualified_column_names(&rewritten);
    // `ENUM("a", "b")` / `SET("a", "b")`: double-quoted members are MySQL
    // string literals, but sqlparser only accepts single quotes there.
    let rewritten = rewrite_enum_set_double_quotes(&rewritten);
    // `ENUM(b'10101')`: a bit literal member is its binary byte sequence;
    // sqlparser's type grammar only takes string literals there.
    let rewritten = rewrite_enum_set_bit_members(&rewritten);
    // `COMMENT "text"`: MySQL (without ANSI_QUOTES) accepts a double-quoted
    // string where sqlparser's column option only takes single quotes.
    let rewritten = rewrite_comment_double_quotes(&rewritten);
    // MySQL `ALTER TABLE t COMMENT = '…'` (no sqlparser grammar).
    let rewritten = rewrite_alter_table_comment(&rewritten);
    // TiDB hypothetical index / hypothetical TiFlash replica DDL.
    let rewritten = rewrite_hypo_ddl(&rewritten);
    // MySQL `CAST(x AS CHAR CHARSET cs)`: no such clause in sqlparser's CAST.
    let rewritten = rewrite_mysql_cast_charset(&rewritten);
    // `ALTER INDEX name [IN]VISIBLE` must precede option stripping below, which
    // would otherwise drop the trailing visibility keyword.
    let rewritten = rewrite_alter_index_visibility(&rewritten)?;
    // `ALTER CONSTRAINT name [NOT] ENFORCED` → marked RENAME COLUMN.
    let rewritten = rewrite_alter_constraint(&rewritten);
    let rewritten = rewrite_alter_drop_key(&rewritten);
    // `DROP GLOBAL TEMPORARY TABLE` → `DROP TEMPORARY TABLE` + GLOBAL marker.
    let rewritten = rewrite_drop_global_temporary(&rewritten, ctx);
    let rewritten = expand_tidb_auto_random_comments(&rewritten);
    let rewritten = rewrite_auto_random_option(&rewritten);
    let rewritten = rewrite_primary_key_nonclustered(&rewritten);
    // TiDB `CREATE TABLE (... PRIMARY KEY (c) CLUSTERED) pre_split_regions=2`:
    // drop index-option/table-option clauses sqlparser rejects.
    let rewritten = strip_tidb_create_table_options(&rewritten, ctx)?;
    // MySQL `INSERT … PARTITION (p0, p1) (cols) VALUES` — sqlparser wants the
    // column list first.
    let rewritten = rewrite_insert_partition_columns(&rewritten);
    // TiDB accepts expression columns in FOREIGN KEY; sqlparser only parses
    // identifiers, so replace an expression key column with the hidden name
    // TiDB assigns (`_V$_<fk>_<pos>`).
    let rewritten = rewrite_foreign_key_expression_columns(&rewritten);
    // TiDB `!` SimpleExpr → opcode.Not2; sqlparser rejects bare `!`.
    let rewritten = rewrite_mysql_bang(&rewritten);
    // TiDB `NEXT VALUE FOR seq` is `nextval(seq)` (no sqlparser grammar).
    let rewritten = rewrite_next_value_for(&rewritten);
    // sqlparser rejects `((SELECT…) UNION ALL (SELECT…)) alias`; unwrap arm parens
    // before paren-from (which would otherwise strip the outer derived parens).
    let rewritten = rewrite_mysql_union_derived_parens(&rewritten);
    // Extract TiDB `TTL = expr` before the composite-interval rewrite below so
    // the stored TTL expression keeps its original unit spelling.
    let (rewritten, ttls, create_affinities) = extract_create_table_ttl(&rewritten)?;
    // sqlparser rejects `INTERVAL '2:30' MINUTE_SECOND`; rewrite for parse and
    // recover TiDB ExplainInfo in frame lowering.
    let rewritten = rewrite_mysql_interval_minute_second(&rewritten);
    // sqlparser's `EXTRACT` only knows single-field units.
    let rewritten = rewrite_extract_composite_units(&rewritten);
    // MySQL `WEIGHT_STRING(expr AS CHAR(n)|BINARY(n))`: sqlparser has no `AS`
    // clause inside a function call, so encode the padding as extra arguments.
    let rewritten = rewrite_weight_string_padding(&rewritten);
    // MySQL `FROM (t)` / `FROM (t1, t2)` — sqlparser only allows NestedJoin with JOIN.
    let rewritten = rewrite_mysql_paren_from(&rewritten);
    let rewritten = rewrite_delete_star_targets(&rewritten);
    let rewritten = rewrite_dml_ignore(&rewritten);
    let rewritten = rewrite_update_comma_join(&rewritten, ctx)?;
    let rewritten = rewrite_show_grants(&rewritten)?;
    let (rewritten, into_outfile) = rewrite_into_outfile(&rewritten);
    let rewritten = rewrite_show_create_database(&rewritten);
    let rewritten = rewrite_show_index(&rewritten);
    // MySQL `TABLE t` is a synonym for `SELECT * FROM t`; `EXPLAIN|DESC TABLE t`
    // explain that select.
    let rewritten = rewrite_table_statements(&rewritten);
    // TiDB `DESC|DESCRIBE|EXPLAIN tbl col` → `SHOW COLUMNS` with a column filter.
    let rewritten = rewrite_describe_column(&rewritten);
    let rewritten = rewrite_admin_show_ddl(&rewritten, ctx)?;
    let rewritten = rewrite_show_bindings(&rewritten);
    let rewritten = rewrite_show_warnings(&rewritten);
    let rewritten = rewrite_show_stats_topn(&rewritten);
    let rewritten = rewrite_show_stats_buckets(&rewritten);
    let rewritten = rewrite_show_stats_histograms(&rewritten);
    let rewritten = rewrite_show_open_tables(&rewritten, ctx);
    let rewritten = rewrite_show_errors(&rewritten);
    let rewritten = rewrite_show_builtins(&rewritten);
    let rewritten = rewrite_show_table_status(&rewritten);
    let rewritten = rewrite_show_next_row_id(&rewritten, ctx);
    let rewritten = rewrite_show_engines(&rewritten);
    let rewritten = rewrite_show_master_status(&rewritten);
    let rewritten = rewrite_show_privileges(&rewritten);
    // MySQL/TiDB `DROP TABLES …` (plural object keyword).
    let rewritten = rewrite_drop_tables(&rewritten);
    let rewritten = rewrite_alter_add_columns_paren(&rewritten);
    let rewritten = rewrite_rename_index(&rewritten);
    let (rewritten, explain_formats) = rewrite_explain_format(&rewritten);
    let rewritten = rewrite_lock_in_share_mode(&rewritten);
    let rewritten = rewrite_lock_of_list(&rewritten);
    // TiDB `GROUP BY expr ASC|DESC` (noop): drop the ordering keyword.
    let rewritten = rewrite_group_by_order(&rewritten, ctx);
    let (rewritten, materialize_hints) = rewrite_cte_materialized(&rewritten);
    let (rewritten, prepares) = extract_prepare_from(&rewritten);
    let (rewritten, create_checks) = extract_create_table_checks(&rewritten)?;
    let (rewritten, create_placement) = extract_create_table_placement(&rewritten)?;
    // TiDB `CREATE DATABASE ... PLACEMENT POLICY <p>` (no sqlparser grammar).
    let rewritten = rewrite_create_database_placement(&rewritten);
    let (rewritten, partitions) = extract_create_table_partitions(&rewritten)?;
    let (rewritten, alter_parts) = extract_alter_partitions(&rewritten)?;
    // TiDB accepts table options anywhere in an `ALTER TABLE` spec list
    // (`MODIFY COLUMN … , COMMENT = '…', CHARSET = utf8mb4`); sqlparser only
    // knows `AUTO_INCREMENT`, so rewrite them to internal `SET (…)` markers.
    let rewritten = rewrite_alter_table_mixed_options(&rewritten);
    // sqlparser rejects `GRANT … IDENTIFIED BY|REQUIRE …`; strip it before the
    // role/grant text splitter would consume the statement up to the grantees.
    let (rewritten, grant_suffix_ops) = extract_grant_auth_suffix(&rewritten)?;
    // sqlparser rejects MySQL `GRANT/REVOKE role TO/FROM user` (no ON).
    let (rewritten, role_ops) = extract_role_grants(&rewritten)?;
    // sqlparser rejects MySQL `CREATE/DROP USER 'u'@'%'`.
    let (rewritten, user_ops) = extract_user_ddl(&rewritten)?;
    // sqlparser rejects TiDB `ANALYZE TABLE t INDEX idx` / multi-table lists.
    let (rewritten, analyze_extras) = extract_analyze_index(&rewritten)?;
    // sqlparser rejects TiDB `CREATE/DROP BINDING`.
    let (rewritten, binding_ops) = extract_binding_ddl(&rewritten)?;
    // sqlparser rejects MySQL `DO` / `SET PASSWORD` / `SHUTDOWN` / `ALTER DATABASE … CHARSET`.
    let (rewritten, misc_ops) = extract_misc_allowlist(&rewritten)?;
    // sqlparser MySQL dialect only partially supports SEQUENCE DDL.
    let (rewritten, seq_ops) = extract_sequence_ddl(&rewritten)?;
    // sqlparser has Hive LOAD DATA INPATH, not MySQL LOAD DATA INFILE.
    let (rewritten, load_ops) = extract_load_data(&rewritten)?;
    // sqlparser comments on but does not capture MySQL `WITH [CASCADED|LOCAL] CHECK OPTION`.
    let (rewritten, view_checks) = extract_view_check_option(&rewritten);
    // TiDB parses a per-arm `LIMIT` before `UNION` and rejects it with 1221.
    reject_union_arm_limit(&rewritten)?;
    // `SHOW … LIKE <identifier>` resolves the identifier as a column (1054).
    reject_show_like_identifier(&rewritten)?;
    // TiDB `START TRANSACTION … AS OF TIMESTAMP <expr>` stale-read txn (the
    // clause has no sqlparser grammar); the operand is resolved by `BEGIN`.
    let (rewritten, begin_as_of) = extract_begin_as_of(&rewritten);
    // `SET TRANSACTION … AS OF TIMESTAMP …` — strip before sqlparser; the
    // session still detects stale-read intent from the original SQL text.
    let rewritten = strip_set_txn_as_of(&rewritten);
    // TiDB `FROM t AS OF TIMESTAMP <expr>` stale read (no sqlparser grammar):
    // spell it as sqlparser's `TIMESTAMP AS OF <expr>` table version.
    let rewritten = rewrite_as_of_timestamp(&rewritten, ctx);
    // MySQL 8 / TiDB `x MEMBER OF (json_array)` — no sqlparser grammar.
    let rewritten = rewrite_member_of(&rewritten);
    // TiDB `TABLESAMPLE REGIONS()` has no sqlparser grammar.
    let rewritten = rewrite_tablesample(&rewritten);
    // `TRIM([BOTH|LEADING|TRAILING] FROM str)` omits the trim pattern;
    // sqlparser treats `FROM` as the start of the expression. Spell the
    // default single-space pattern explicitly.
    let rewritten = rewrite_trim_missing_pattern(&rewritten);
    let rewritten = rewrite_index_hint_for(&rewritten);
    let rewritten = rewrite_backslash_null(&rewritten);
    let stmts =
        Parser::parse_sql(&dialect(), &rewritten).map_err(|e| tidb_parse_error(&rewritten, &e))?;
    let mut flags = pessimistic_flags.into_iter();
    let mut ttls = ttls.into_iter();
    let mut create_affinities = create_affinities.into_iter();
    let mut create_checks = create_checks.into_iter();
    let mut create_placement = create_placement.into_iter();
    let mut partitions = partitions.into_iter();
    let mut alter_parts = alter_parts.into_iter();
    let mut prepares = prepares.into_iter();
    let mut role_ops = role_ops.into_iter();
    let mut user_ops = user_ops.into_iter();
    let mut grant_suffix_ops = grant_suffix_ops.into_iter();
    let mut analyze_extras = analyze_extras.into_iter();
    let mut binding_ops = binding_ops.into_iter();
    let mut misc_ops = misc_ops.into_iter();
    let mut seq_ops = seq_ops.into_iter();
    let mut load_ops = load_ops.into_iter();
    let mut view_checks = view_checks.into_iter();
    let mut explain_formats = explain_formats.into_iter();
    let mut begin_as_of = begin_as_of.into_iter();
    let mut materialize_hints = materialize_hints;
    let mut out = Vec::new();
    let mut into_outfile = into_outfile;
    for stmt in &stmts {
        let mut lowered = lower_statement(stmt, ctx)?;
        if into_outfile {
            match &mut lowered {
                Statement::Select(select) => {
                    select.into_outfile = true;
                    into_outfile = false;
                }
                Statement::SetOpr(set) => {
                    set.first.into_outfile = true;
                    into_outfile = false;
                }
                _ => {}
            }
        }
        if let Statement::Explain(explain) = &mut lowered
            && let Some(Some(fmt)) = explain_formats.next()
        {
            explain.format = fmt;
        }
        if let Statement::CreateView(create) = &mut lowered
            && let Some(Some(opt)) = view_checks.next()
        {
            create.check_option = opt;
        }
        if let Statement::Begin(begin) = &mut lowered
            && flags.next() == Some(true)
        {
            begin.pessimistic = true;
        }
        if let Statement::Begin(begin) = &mut lowered
            && let Some(Some(raw)) = begin_as_of.next()
        {
            begin.as_of_ts = Some(raw);
        }
        if let Statement::Show(show) = &mut lowered {
            decode_show_grants(show);
            decode_show_index(show);
            decode_describe_column(show);
            decode_show_ddl_jobs(show);
            decode_show_bindings(show);
            decode_show_warnings(show);
            decode_show_next_row_id(show, ctx);
            decode_show_engines(show);
            decode_show_master_status(show);
            decode_show_privileges(show);
            decode_show_stats_topn(show);
            decode_show_stats_buckets(show);
            decode_show_stats_histograms(show);
            decode_show_open_tables(show, ctx);
            decode_show_errors(show);
            decode_show_builtins(show);
            decode_show_table_status(show);
        }
        if let Statement::CreateTable(create) = &mut lowered {
            create.ttl = ttls.next().flatten();
            create.affinity = create_affinities.next().flatten();
            create.partition = partitions.next().flatten();
            create.checks = create_checks.next().unwrap_or_default();
            create.placement_policy = create_placement.next().flatten();
        }
        if let Statement::AlterTable(alter) = &mut lowered
            && let Some(op) = alter_parts.next().flatten()
        {
            match op {
                AlterPartOp::Add { defs, count } => {
                    alter
                        .specs
                        .push(AlterTableSpec::AddPartition { defs, count });
                }
                AlterPartOp::PlacementPolicy { partition, policy } => match partition {
                    Some(partition) => alter
                        .specs
                        .push(AlterTableSpec::PartitionPlacementPolicy { partition, policy }),
                    None => alter.specs.push(AlterTableSpec::TableOption {
                        name: "PLACEMENT_POLICY".to_string(),
                        value: policy.unwrap_or_else(|| "default".to_string()),
                    }),
                },
                AlterPartOp::Unsupported(msg) => {
                    alter
                        .specs
                        .push(AlterTableSpec::UnsupportedPartitionOp(msg));
                }
                AlterPartOp::Validation { with } => {
                    alter.specs.push(AlterTableSpec::Validation { with });
                }
                AlterPartOp::OrderBy => {
                    alter.specs.push(AlterTableSpec::OrderBy);
                }
                AlterPartOp::AnalyzePartition(names) => {
                    alter.specs.push(AlterTableSpec::AnalyzePartition { names });
                }
                AlterPartOp::FirstPartition(bound) => {
                    alter.specs.push(AlterTableSpec::FirstPartition { bound });
                }
                AlterPartOp::LastPartition(bound) => {
                    alter.specs.push(AlterTableSpec::LastPartition { bound });
                }
                AlterPartOp::MergeFirstPartition(bound) => {
                    alter.specs.push(AlterTableSpec::UnsupportedPartitionOp(
                        "MERGE FIRST PARTITION".to_string(),
                    ));
                    let _ = bound;
                }
                AlterPartOp::SplitMaxvaluePartition(bound) => {
                    alter.specs.push(AlterTableSpec::UnsupportedPartitionOp(
                        "SPLIT LAST PARTITION".to_string(),
                    ));
                    let _ = bound;
                }
                AlterPartOp::Repartition {
                    option,
                    update_indexes,
                } => {
                    alter.specs.push(AlterTableSpec::Repartition {
                        option,
                        update_indexes,
                    });
                }
                AlterPartOp::Drop { if_exists, names } => {
                    alter
                        .specs
                        .push(AlterTableSpec::DropPartition { if_exists, names });
                }
                AlterPartOp::Exchange { partition, table } => {
                    alter
                        .specs
                        .push(AlterTableSpec::ExchangePartition { partition, table });
                }
                AlterPartOp::Options(options) => {
                    for (name, value) in options {
                        validate_table_option(&name)?;
                        validate_alter_charset_option(&name, &value)?;
                        alter
                            .specs
                            .push(AlterTableSpec::TableOption { name, value });
                    }
                }
                AlterPartOp::Ttl(spec) => alter.specs.push(spec),
                AlterPartOp::Cache(cached) => alter.specs.push(AlterTableSpec::Cache { cached }),
                AlterPartOp::ConvertCharset { charset, collate } => {
                    alter
                        .specs
                        .push(AlterTableSpec::ConvertCharset { charset, collate });
                }
                AlterPartOp::Affinity(value) => {
                    alter.specs.push(AlterTableSpec::SetAffinity(value));
                }
                AlterPartOp::RemovePartitioning => {
                    alter.specs.push(AlterTableSpec::RemovePartitioning);
                }
                AlterPartOp::ReorganizePartition { names, defs } => {
                    alter
                        .specs
                        .push(AlterTableSpec::ReorganizePartition { names, defs });
                }
                AlterPartOp::CoalescePartition(num) => {
                    alter.specs.push(AlterTableSpec::CoalescePartition(num));
                }
                AlterPartOp::TruncatePartition(names) => {
                    alter
                        .specs
                        .push(AlterTableSpec::TruncatePartition { names });
                }
                AlterPartOp::Attributes {
                    partition,
                    attributes,
                } => alter.specs.push(AlterTableSpec::Attributes {
                    partition,
                    attributes,
                }),
            }
        }
        if let Statement::Prepare(prepare) = &mut lowered
            && let Some(sql) = prepares.next().flatten()
        {
            prepare.sql = sql;
        }
        if let Statement::AnalyzeTable(analyze) = &mut lowered
            && let Some((indexes, tables, columns, buckets, topn)) = analyze_extras.next().flatten()
        {
            analyze.indexes = indexes;
            analyze.columns = columns;
            analyze.bucket_count = buckets;
            analyze.topn_count = topn;
            if tables.len() > 1 {
                analyze.tables = tables
                    .into_iter()
                    .map(|n| TableName::new(None, n))
                    .collect();
                if let Some(first) = analyze.tables.first().cloned() {
                    analyze.table = first;
                }
            }
        }
        // Placeholders from extract_role_grants / extract_user_ddl become Set NAMES.
        if matches!(&lowered, Statement::Set(s) if is_placeholder(s, "__sealdb_role__"))
            && let Some(op) = role_ops.next().flatten()
        {
            lowered = op;
        }
        if matches!(&lowered, Statement::Set(s) if is_placeholder(s, "__sealdb_user__"))
            && let Some(op) = user_ops.next().flatten()
        {
            lowered = op;
        }
        if let Statement::Grant(grant) = &mut lowered
            && let Some(Some((auth, require, _))) = grant_suffix_ops.next()
        {
            grant.auth = auth;
            grant.require = require;
        }
        if matches!(&lowered, Statement::Set(s) if is_placeholder(s, "__sealdb_binding__"))
            && let Some(op) = binding_ops.next().flatten()
        {
            lowered = op;
        }
        if matches!(&lowered, Statement::Set(s) if is_placeholder(s, "__sealdb_misc__"))
            && let Some(op) = misc_ops.next().flatten()
        {
            lowered = op;
        }
        if matches!(&lowered, Statement::Set(s) if is_placeholder(s, "__sealdb_seq__"))
            && let Some(op) = seq_ops.next().flatten()
        {
            lowered = op;
        }
        if matches!(&lowered, Statement::Set(s) if is_placeholder(s, "__sealdb_load__"))
            && let Some(op) = load_ops.next().flatten()
        {
            lowered = op;
        }
        apply_cte_materialize(&mut lowered, &mut materialize_hints);
        if let Statement::Select(sel) = &mut lowered {
            attach_projection_texts(sel, projection_texts.as_ref());
        }
        if let Statement::SetOpr(set) = &mut lowered {
            attach_projection_texts(&mut set.first, projection_texts.as_ref());
        }
        if let Statement::CreateView(view) = &mut lowered {
            // CREATE VIEW AS SELECT … — capture the view body's select-list
            // texts so unnamed window/expression columns keep TiDB names.
            let body_texts = capture_select_projections_after_as(&name_sql);
            attach_projection_texts(&mut view.select, body_texts.as_ref());
        }
        out.push(lowered);
    }
    Ok(out)
}

/// Content of the first SQL string literal in a select-list text, or `None`
/// when the text does not start with a quoted string. TiDB names a plain
/// string-literal projection from its first literal (adjacent literals are
/// concatenated when evaluated, but `Field.Text()` keeps the first one).
pub fn first_string_literal_value(text: &str) -> Option<String> {
    let trimmed = text.trim_start();
    let quote = *trimmed.as_bytes().first()?;
    if quote != b'\'' && quote != b'"' {
        return None;
    }
    let rest = &trimmed[1..];
    let mut escaped = false;
    let mut chars = rest.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch as u8 == quote {
            if chars.peek().is_some_and(|(_, next)| *next == ch) {
                chars.next();
                continue;
            }
            return Some(unescape_mysql_literal(&rest[..idx], quote));
        }
    }
    None
}

/// TiDB `SelectField.Text()` result: the select-list source text with the
/// MySQL special-comment markers removed. `parser.SpecFieldPattern`
/// (`/*!`, `/*!M?NNNNN`, `*/`) is replaced through `parser.TrimComment`, so
/// every `*/` disappears and a trailing optimizer hint keeps its body only —
/// `count(*) /*+ stream_agg() */` becomes `count(*) /*+ stream_agg() `.
pub fn trim_field_comment(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            out.push_str(&text[last..i]);
            i += 2;
            last = i;
            continue;
        }
        if bytes[i] == b'/' && bytes[i + 1] == b'*' && bytes.get(i + 2) == Some(&b'!') {
            // `/*!` plus an optional `M?NNNNN` version prefix (5 or 6 digits).
            let mut j = i + 3;
            if j < bytes.len() && (bytes[j] == b'M' || bytes[j] == b'm') {
                j += 1;
            }
            let digits = j;
            while j < bytes.len() && bytes[j].is_ascii_digit() && j - digits < 6 {
                j += 1;
            }
            out.push_str(&text[last..i]);
            i = if j - digits >= 5 { j } else { i + 3 };
            last = i;
            continue;
        }
        i += 1;
    }
    out.push_str(&text[last..]);
    out
}

/// Optimizer-hint names TiDB recognises (`parser.hintTokenMap`). An unknown
/// name inside `/*+ … */` is reported as warning 8061 and ignored.
const KNOWN_HINT_NAMES: &[&str] = &[
    "JOIN_FIXED_ORDER",
    "JOIN_ORDER",
    "JOIN_PREFIX",
    "JOIN_SUFFIX",
    "BKA",
    "NO_BKA",
    "BNL",
    "NO_BNL",
    "HASH_JOIN",
    "HASH_JOIN_BUILD",
    "HASH_JOIN_PROBE",
    "NO_HASH_JOIN",
    "MERGE",
    "NO_MERGE",
    "INDEX_MERGE",
    "NO_INDEX_MERGE",
    "MRR",
    "NO_MRR",
    "NO_ICP",
    "NO_RANGE_OPTIMIZATION",
    "SKIP_SCAN",
    "NO_SKIP_SCAN",
    "SEMIJOIN",
    "NO_SEMIJOIN",
    "MAX_EXECUTION_TIME",
    "SET_VAR",
    "RESOURCE_GROUP",
    "QB_NAME",
    "HYPO_INDEX",
    "AGG_TO_COP",
    "LIMIT_TO_COP",
    "IGNORE_PLAN_CACHE",
    "WRITE_SLOW_LOG",
    "HASH_AGG",
    "MPP_1PHASE_AGG",
    "MPP_2PHASE_AGG",
    "IGNORE_INDEX",
    "INL_HASH_JOIN",
    "INDEX_HASH_JOIN",
    "NO_INDEX_HASH_JOIN",
    "INL_JOIN",
    "INDEX_JOIN",
    "NO_INDEX_JOIN",
    "INL_MERGE_JOIN",
    "INDEX_MERGE_JOIN",
    "NO_INDEX_MERGE_JOIN",
    "MEMORY_QUOTA",
    "NO_SWAP_JOIN_INPUTS",
    "QUERY_TYPE",
    "READ_CONSISTENT_REPLICA",
    "READ_FROM_STORAGE",
    "BROADCAST_JOIN",
    "SHUFFLE_JOIN",
    "MERGE_JOIN",
    "NO_MERGE_JOIN",
    "STREAM_AGG",
    "SWAP_JOIN_INPUTS",
    "USE_INDEX_MERGE",
    "USE_INDEX",
    "ORDER_INDEX",
    "NO_ORDER_INDEX",
    "INDEX_LOOKUP_PUSHDOWN",
    "NO_INDEX_LOOKUP_PUSHDOWN",
    "USE_PLAN_CACHE",
    "USE_TOJA",
    "TIME_RANGE",
    "USE_CASCADES",
    "NTH_PLAN",
    "FORCE_INDEX",
    "STRAIGHT_JOIN",
    "LEADING",
    "SEMI_JOIN_REWRITE",
    "NO_DECORRELATE",
    "TIDB_HJ",
    "TIDB_INLJ",
    "TIDB_SMJ",
];

/// Keywords a `/*+ … */` block may directly follow (`parser.hintedTokens`).
const HINTABLE_KEYWORDS: &[&str] = &[
    "SELECT",
    "INSERT",
    "REPLACE",
    "UPDATE",
    "DELETE",
    "CREATE",
    "PARTITION",
];

/// TiDB hint warnings for one statement text:
///
/// * 8066 `ErrWarnOptimizerHintWrongPos` — the `/*+ … */` block does not
///   directly follow `SELECT` / `INSERT` / `REPLACE` / `UPDATE` / `DELETE` /
///   `CREATE` / `PARTITION`, so MySQL/TiDB report a warning and ignore it.
/// * 8061 `ErrWarnOptimizerHintUnsupportedHint` — a hint name that TiDB does
///   not know, reported as written.
/// * 1815 — `INL_MERGE_JOIN(…)` / `INDEX_MERGE_JOIN(…)` with table arguments
///   is deprecated: TiDB emits `ErrInternal` 1815 and drops the hint
///   (`hint.go` `case HintINLMJ`).
///
/// Warnings are generated during parsing in TiDB, so they precede any
/// execution warning of the same statement.
pub fn hint_warnings(text: &str) -> Vec<(i32, String)> {
    const WRONG_POS: i32 = 8066;
    const UNSUPPORTED: i32 = 8061;
    const INDEX_MERGE_JOIN_DEPRECATED: i32 = 1815;
    let mut out = Vec::new();
    let mut nth_plan_params: Vec<i64> = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i + 2 < bytes.len() {
        if !(bytes[i] == b'/' && bytes[i + 1] == b'*' && bytes[i + 2] == b'+') {
            i += 1;
            continue;
        }
        let Some(close) = text[i + 3..].find("*/").map(|off| i + 3 + off) else {
            break;
        };
        let inner = &text[i + 3..close];
        if !hint_block_follows_hintable_keyword(&text[..i]) {
            out.push((
                WRONG_POS,
                "Optimizer hint can only be followed by certain keywords like SELECT, INSERT, etc."
                    .to_string(),
            ));
        } else {
            let lower_inner = inner.to_ascii_lowercase();
            // `/*+ use_index_merge() */`: TiDB's hint parser rejects an empty
            // argument list at parse time (`ErrParse` 1064 as a warning).
            let mut scan = 0usize;
            while let Some(pos) = lower_inner[scan..].find("use_index_merge") {
                let name_start = scan + pos;
                let name_end = name_start + "use_index_merge".len();
                let after_ws = inner[name_end..]
                    .chars()
                    .take_while(|c| c.is_whitespace())
                    .count();
                let open = name_end + after_ws;
                if inner.as_bytes().get(open) == Some(&b'(') {
                    let inner_ws = inner[open + 1..]
                        .chars()
                        .take_while(|c| c.is_whitespace())
                        .count();
                    let rparen = open + 1 + inner_ws;
                    if inner.as_bytes().get(rparen) == Some(&b')') {
                        let abs = i + 3 + rparen;
                        let line = text[..abs].bytes().filter(|b| *b == b'\n').count() + 1;
                        let line_start = text[..abs].rfind('\n').map_or(0, |p| p + 1);
                        let col = abs - line_start + 1;
                        let near_end = (close + 2).min(text.len());
                        out.push((
                            1064,
                            format!(
                                "Optimizer hint syntax error at line {line} column {col} near \"{}\" ",
                                &text[abs..near_end]
                            ),
                        ));
                    }
                }
                scan = name_end;
            }
            let mut nth_base = 0usize;
            while let Some(pos) = lower_inner[nth_base..].find("nth_plan(") {
                let open = nth_base + pos + "nth_plan(".len();
                let Some(end) = inner[open..].find(')') else {
                    break;
                };
                if let Ok(parsed) = inner[open..open + end].trim().parse::<i64>() {
                    nth_plan_params.push(parsed);
                }
                nth_base = open + end + 1;
            }
            for (name, has_args) in hint_items_in_block(inner) {
                if !KNOWN_HINT_NAMES
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(&name))
                {
                    out.push((
                        UNSUPPORTED,
                        format!("Optimizer hint {name} is not supported by TiDB and is ignored"),
                    ));
                } else if has_args
                    && (name.eq_ignore_ascii_case("inl_merge_join")
                        || name.eq_ignore_ascii_case("index_merge_join"))
                {
                    out.push((
                        INDEX_MERGE_JOIN_DEPRECATED,
                        "The INDEX MERGE JOIN hint is deprecated for usage, try other hints."
                            .to_string(),
                    ));
                }
            }
        }
        i = close + 2;
    }
    if nth_plan_params.len() > 1 {
        let last = nth_plan_params.last().copied().unwrap_or_default();
        out.push((
            1105,
            format!(
                "NTH_PLAN() is defined more than once, only the last definition takes effect: NTH_PLAN({last})"
            ),
        ));
    }
    out
}

/// Previous significant token before `/*+` is one of [`HINTABLE_KEYWORDS`].
fn hint_block_follows_hintable_keyword(prefix: &str) -> bool {
    let bytes = prefix.as_bytes();
    let mut i = bytes.len();
    loop {
        while i > 0 && bytes[i - 1].is_ascii_whitespace() {
            i -= 1;
        }
        // A comment between the keyword and the hint does not change the
        // previous token (`/* c */ /*+ h() */` still follows the keyword).
        if i >= 2 && bytes[i - 2] == b'*' && bytes[i - 1] == b'/' {
            let Some(open) = prefix[..i - 2].rfind("/*") else {
                return false;
            };
            i = open;
            continue;
        }
        break;
    }
    let end = i;
    while i > 0 && is_ident_byte(bytes[i - 1]) {
        i -= 1;
    }
    if i == end {
        return false;
    }
    let token = &prefix[i..end];
    HINTABLE_KEYWORDS
        .iter()
        .any(|kw| kw.eq_ignore_ascii_case(token))
}

/// Hint items of one `/*+ … */` body, in source order: each comma-separated
/// item starts with its name (`use_index(t1 idx)`); the optional query-block
/// name (`@qb use_index(…)`) precedes it. The flag reports whether the item
/// carries arguments: TiDB's `Hint.Tables` is only non-nil for `hint(…)`,
/// which the deprecated `INL_MERGE_JOIN` warning keys on.
fn hint_items_in_block(inner: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut item = String::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    for ch in inner.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            item.push(ch);
            continue;
        }
        match ch {
            '\'' | '"' | '`' => {
                quote = Some(ch);
                item.push(ch);
            }
            '(' => {
                depth += 1;
                item.push(ch);
            }
            ')' => {
                depth -= 1;
                item.push(ch);
            }
            ',' if depth == 0 => {
                push_hint_item(&item, &mut out);
                item.clear();
            }
            _ => item.push(ch),
        }
    }
    push_hint_item(&item, &mut out);
    out
}

fn push_hint_item(item: &str, out: &mut Vec<(String, bool)>) {
    if let Some(name) = hint_item_name(item) {
        out.push(name);
    }
}

/// Hint name plus whether an argument list follows it (`name(…)`).
fn hint_item_name(item: &str) -> Option<(String, bool)> {
    let mut rest = item.trim_start();
    if rest.starts_with('@') {
        // `@qb_name hint_name(…)`
        let after_at = &rest[1..];
        let end = after_at
            .find(|c: char| c.is_whitespace())
            .unwrap_or(after_at.len());
        rest = after_at[end..].trim_start();
    }
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
        .unwrap_or(rest.len());
    if end < 2 {
        return None;
    }
    let has_args = rest[end..].trim_start().starts_with('(');
    Some((rest[..end].to_string(), has_args))
}

/// Attach TiDB-style original select-list texts for projection naming.
fn attach_projection_texts(sel: &mut SelectStmt, texts: Option<&Vec<String>>) {
    let Some(texts) = texts else {
        return;
    };
    for (field, text) in sel.fields.iter_mut().zip(texts.iter()) {
        if field.orig_text.is_none() {
            field.orig_text = Some(text.clone());
        }
    }
}

/// `CREATE VIEW … AS SELECT …` — locate the view body and reuse SELECT capture.
fn capture_select_projections_after_as(sql: &str) -> Option<Vec<String>> {
    let bytes = sql.as_bytes();
    let mut i = skip_ws_and_comments(bytes, 0);
    if !keyword_at(bytes, i, "CREATE") {
        return None;
    }
    // Scan for the view body's `AS SELECT` (skip DEFINER / ALGORITHM tokens).
    while i < bytes.len() {
        i = skip_ws_and_comments(bytes, i);
        if i >= bytes.len() {
            break;
        }
        if keyword_at(bytes, i, "AS") {
            let mut after = skip_ws_and_comments(bytes, i + "AS".len());
            if after < bytes.len() && bytes[after] == b'(' {
                after = skip_ws_and_comments(bytes, after + 1);
            }
            if keyword_at(bytes, after, "SELECT") || keyword_at(bytes, after, "WITH") {
                return capture_select_projections(&sql[after..]);
            }
        }
        // Advance one token / quoted span; always make progress.
        let start = i;
        if bytes[i] == b'\'' || bytes[i] == b'"' || bytes[i] == b'`' {
            i = skip_quoted(bytes, i);
        } else if bytes[i] == b'(' {
            i = skip_balanced(bytes, i);
        } else {
            i = skip_ident_or_quoted(bytes, i);
        }
        if i <= start {
            i = start + 1;
        }
    }
    None
}

/// Extract top-level SELECT projection snippets from original SQL (TiDB `field.Text()`).
/// Returns `None` when the statement is not a plain SELECT / EXPLAIN SELECT.
fn capture_select_projections(sql: &str) -> Option<Vec<String>> {
    let bytes = sql.as_bytes();
    let mut i = skip_ws_and_comments(bytes, 0);
    // EXPLAIN [FORMAT …] SELECT … / DESC[RIBE] …
    if keyword_at(bytes, i, "EXPLAIN") {
        i = skip_ws_and_comments(bytes, i + "EXPLAIN".len());
        if keyword_at(bytes, i, "FORMAT") {
            i = skip_ws_and_comments(bytes, i + "FORMAT".len());
            if i < bytes.len() && bytes[i] == b'=' {
                i = skip_ws_and_comments(bytes, i + 1);
            }
            if i < bytes.len() && (bytes[i] == b'\'' || bytes[i] == b'"' || bytes[i] == b'`') {
                i = skip_quoted(bytes, i);
            } else {
                i = skip_ident_or_quoted(bytes, i);
            }
            i = skip_ws_and_comments(bytes, i);
        }
    } else if keyword_at(bytes, i, "DESCRIBE") || keyword_at(bytes, i, "DESC") {
        let kw = if keyword_at(bytes, i, "DESCRIBE") {
            "DESCRIBE"
        } else {
            "DESC"
        };
        i = skip_ws_and_comments(bytes, i + kw.len());
        // DESC FORMAT='brief' SELECT … — same as EXPLAIN FORMAT.
        if keyword_at(bytes, i, "FORMAT") {
            i = skip_ws_and_comments(bytes, i + "FORMAT".len());
            if i < bytes.len() && bytes[i] == b'=' {
                i = skip_ws_and_comments(bytes, i + 1);
            }
            if i < bytes.len() && (bytes[i] == b'\'' || bytes[i] == b'"' || bytes[i] == b'`') {
                i = skip_quoted(bytes, i);
            } else {
                i = skip_ident_or_quoted(bytes, i);
            }
            i = skip_ws_and_comments(bytes, i);
        }
    }
    // WITH … SELECT — skip CTE list until the main SELECT.
    if keyword_at(bytes, i, "WITH") {
        i = skip_ws_and_comments(bytes, i + "WITH".len());
        if keyword_at(bytes, i, "RECURSIVE") {
            i = skip_ws_and_comments(bytes, i + "RECURSIVE".len());
        }
        loop {
            // cte_name [ (cols) ] AS ( query )
            i = skip_ident_or_quoted(bytes, i);
            i = skip_ws_and_comments(bytes, i);
            if i < bytes.len() && bytes[i] == b'(' {
                i = skip_balanced(bytes, i);
                i = skip_ws_and_comments(bytes, i);
            }
            if !keyword_at(bytes, i, "AS") {
                return None;
            }
            i = skip_ws_and_comments(bytes, i + "AS".len());
            if i >= bytes.len() || bytes[i] != b'(' {
                return None;
            }
            i = skip_balanced(bytes, i);
            i = skip_ws_and_comments(bytes, i);
            if i < bytes.len() && bytes[i] == b',' {
                i = skip_ws_and_comments(bytes, i + 1);
                continue;
            }
            break;
        }
    }
    if !keyword_at(bytes, i, "SELECT") {
        return None;
    }
    i = skip_ws_and_comments(bytes, i + "SELECT".len());
    if keyword_at(bytes, i, "DISTINCT") || keyword_at(bytes, i, "ALL") {
        let kw = if keyword_at(bytes, i, "DISTINCT") {
            "DISTINCT"
        } else {
            "ALL"
        };
        i = skip_ws_and_comments(bytes, i + kw.len());
    }
    let start = i;
    // Projection ends at top-level FROM / WHERE / GROUP / HAVING / ORDER / LIMIT / FOR / ; / EOF.
    let mut depth = 0i32;
    let mut in_sq = false;
    let mut in_dq = false;
    let mut in_bt = false;
    let mut end = bytes.len();
    while i < bytes.len() {
        let c = bytes[i];
        if in_sq {
            if c == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_sq = false;
            } else if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_dq {
            if c == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    i += 2;
                    continue;
                }
                in_dq = false;
            } else if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_bt {
            if c == b'`' {
                in_bt = false;
            }
            i += 1;
            continue;
        }
        match c {
            b'\'' => in_sq = true,
            b'"' => in_dq = true,
            b'`' => in_bt = true,
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b';' if depth == 0 => {
                end = i;
                break;
            }
            _ if depth == 0
                && (keyword_at(bytes, i, "FROM")
                    || keyword_at(bytes, i, "WHERE")
                    || keyword_at(bytes, i, "GROUP")
                    || keyword_at(bytes, i, "HAVING")
                    || keyword_at(bytes, i, "ORDER")
                    || keyword_at(bytes, i, "LIMIT")
                    || keyword_at(bytes, i, "FOR")
                    || keyword_at(bytes, i, "UNION")
                    || keyword_at(bytes, i, "INTERSECT")
                    || keyword_at(bytes, i, "EXCEPT")
                    || keyword_at(bytes, i, "WINDOW")) =>
            {
                end = i;
                break;
            }
            _ => {}
        }
        i += 1;
    }
    let list = sql[start..end].trim();
    if list.is_empty() {
        return None;
    }
    Some(split_select_list(list))
}

fn skip_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    loop {
        i = skip_ws(bytes, i);
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        // MySQL `--` comment requires whitespace (or EOL) after `--`.
        if i + 1 < bytes.len()
            && bytes[i] == b'-'
            && bytes[i + 1] == b'-'
            && (i + 2 >= bytes.len() || bytes[i + 2].is_ascii_whitespace() || bytes[i + 2] == b'\n')
        {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i < bytes.len() && bytes[i] == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        break;
    }
    i
}

fn skip_balanced(bytes: &[u8], mut i: usize) -> usize {
    if i >= bytes.len() || bytes[i] != b'(' {
        return i;
    }
    let mut depth = 0i32;
    let mut in_sq = false;
    let mut in_dq = false;
    let mut in_bt = false;
    while i < bytes.len() {
        let c = bytes[i];
        if in_sq {
            if c == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_sq = false;
            } else if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_dq {
            if c == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    i += 2;
                    continue;
                }
                in_dq = false;
            } else if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_bt {
            if c == b'`' {
                in_bt = false;
            }
            i += 1;
            continue;
        }
        match c {
            b'\'' => in_sq = true,
            b'"' => in_dq = true,
            b'`' => in_bt = true,
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    i
}

fn split_select_list(list: &str) -> Vec<String> {
    let bytes = list.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut depth = 0i32;
    let mut in_sq = false;
    let mut in_dq = false;
    let mut in_bt = false;
    while i < bytes.len() {
        let c = bytes[i];
        if in_sq {
            if c == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_sq = false;
            } else if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_dq {
            if c == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    i += 2;
                    continue;
                }
                in_dq = false;
            } else if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_bt {
            if c == b'`' {
                in_bt = false;
            }
            i += 1;
            continue;
        }
        match c {
            b'\'' => in_sq = true,
            b'"' => in_dq = true,
            b'`' => in_bt = true,
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                out.push(list[start..i].trim().to_string());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let last = list[start..].trim();
    if !last.is_empty() {
        out.push(last.to_string());
    }
    out
}

fn is_placeholder(stmt: &SetStmt, marker: &str) -> bool {
    matches!(
        stmt.assignments.as_slice(),
        [SetAssignment { name, value, .. }]
            if name.eq_ignore_ascii_case("names") && value.eq_ignore_ascii_case(marker)
    )
}

fn lower_statement(stmt: &SqlStatement, ctx: &ParseContext) -> Result<Statement> {
    match stmt {
        SqlStatement::Query(query) => lower_query_stmt(query, ctx),
        SqlStatement::CreateDatabase {
            db_name,
            if_not_exists,
            default_charset,
            default_collation,
            ..
        } => Ok(Statement::CreateDatabase(CreateDatabaseStmt {
            if_not_exists: *if_not_exists,
            name: object_name_last(db_name)?,
            charset: default_charset.clone(),
            collate: default_collation.clone(),
        })),
        SqlStatement::CreateSchema {
            schema_name,
            if_not_exists,
            ..
        } => Ok(Statement::CreateDatabase(CreateDatabaseStmt {
            if_not_exists: *if_not_exists,
            name: schema_name_last(schema_name)?,
            charset: None,
            collate: None,
        })),
        SqlStatement::CreateTable(create) => lower_create_table(create, ctx),
        SqlStatement::CreateView(create) => lower_create_view(create, ctx),
        SqlStatement::CreateIndex(create) => lower_create_index(create, ctx),
        SqlStatement::Truncate(truncate) => lower_truncate(truncate),
        SqlStatement::Drop {
            object_type: ObjectType::Index,
            if_exists,
            names,
            table,
            ..
        } => {
            let table = table
                .as_ref()
                .ok_or_else(|| Error::unsupported("DROP INDEX without ON"))?;
            let name = names
                .first()
                .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "missing index name"))?;
            if names.len() != 1 {
                return Err(Error::unsupported("DROP INDEX multiple names"));
            }
            Ok(Statement::DropIndex(DropIndexStmt {
                if_exists: *if_exists,
                table: object_table_name(table)?,
                name: object_name_last(name)?,
            }))
        }
        SqlStatement::AlterTable(alter) => lower_alter_table(alter, ctx),
        SqlStatement::RenameTable(renames) => lower_rename_tables(renames),
        SqlStatement::Drop {
            object_type,
            if_exists,
            names,
            temporary,
            ..
        } => match object_type {
            ObjectType::Database | ObjectType::Schema => {
                let name = names
                    .first()
                    .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "missing database name"))?;
                Ok(Statement::DropDatabase(DropDatabaseStmt {
                    if_exists: *if_exists,
                    name: object_name_last(name)?,
                }))
            }
            ObjectType::Table => {
                let global_temporary = *temporary && take_drop_global_temp_flag(ctx);
                Ok(Statement::DropTable(DropTableStmt {
                    if_exists: *if_exists,
                    tables: names
                        .iter()
                        .map(object_table_name)
                        .collect::<Result<Vec<_>>>()?,
                    is_view: false,
                    temporary: *temporary,
                    global_temporary,
                }))
            }
            ObjectType::View => Ok(Statement::DropTable(DropTableStmt {
                if_exists: *if_exists,
                tables: names
                    .iter()
                    .map(object_table_name)
                    .collect::<Result<Vec<_>>>()?,
                is_view: true,
                temporary: false,
                global_temporary: false,
            })),
            ObjectType::Role => Ok(Statement::DropRole(DropRoleStmt {
                if_exists: *if_exists,
                roles: names
                    .iter()
                    .map(role_from_object_name)
                    .collect::<Result<Vec<_>>>()?,
            })),
            other => Err(Error::unsupported(format!("DROP {other}"))),
        },
        SqlStatement::CreateRole(create) => Ok(Statement::CreateRole(CreateRoleStmt {
            if_not_exists: create.if_not_exists,
            roles: create
                .names
                .iter()
                .map(role_from_object_name)
                .collect::<Result<Vec<_>>>()?,
        })),
        SqlStatement::ShowCreate {
            obj_type: ShowCreateObject::Table,
            obj_name,
        } => {
            let table = object_table_name(obj_name)?;
            if table
                .schema
                .as_deref()
                .is_some_and(|schema| schema.eq_ignore_ascii_case(SHOW_CREATE_DB_SCHEMA))
            {
                Ok(Statement::Show(ShowStmt {
                    kind: ShowStmtKind::CreateDatabase,
                    db_name: Some(table.name),
                    table: None,
                    user: None,
                    using_roles: Vec::new(),
                    full: false,
                    pattern: None,
                    column: None,
                    var_scope: ShowVarScope::Session,
                    filter: None,
                }))
            } else {
                Ok(Statement::Show(ShowStmt {
                    kind: ShowStmtKind::CreateTable,
                    db_name: None,
                    table: Some(table),
                    user: None,
                    using_roles: Vec::new(),
                    full: false,
                    pattern: None,
                    column: None,
                    var_scope: ShowVarScope::Session,
                    filter: None,
                }))
            }
        }
        SqlStatement::ShowCreate {
            obj_type: ShowCreateObject::View,
            obj_name,
        } => Ok(Statement::Show(ShowStmt {
            kind: ShowStmtKind::CreateView,
            db_name: None,
            table: Some(object_table_name(obj_name)?),
            user: None,
            using_roles: Vec::new(),
            full: false,
            pattern: None,
            column: None,
            var_scope: ShowVarScope::Session,
            filter: None,
        })),
        SqlStatement::ShowDatabases { show_options, .. }
        | SqlStatement::ShowSchemas { show_options, .. } => Ok(Statement::Show(ShowStmt {
            kind: ShowStmtKind::Databases,
            db_name: None,
            table: None,
            user: None,
            using_roles: Vec::new(),
            full: false,
            pattern: show_like_pattern(show_options),
            column: None,
            var_scope: ShowVarScope::Session,
            filter: None,
        })),
        SqlStatement::ShowTables {
            full, show_options, ..
        } => Ok(Statement::Show(ShowStmt {
            kind: ShowStmtKind::Tables,
            db_name: show_options
                .show_in
                .as_ref()
                .and_then(|inn| inn.parent_name.as_ref())
                .map(object_name_last)
                .transpose()?,
            table: None,
            user: None,
            using_roles: Vec::new(),
            full: *full,
            pattern: show_like_pattern(show_options),
            column: None,
            var_scope: ShowVarScope::Session,
            filter: show_where_filter(show_options, ctx)?,
        })),
        SqlStatement::ShowCharset(show) => Ok(Statement::Show(ShowStmt {
            kind: ShowStmtKind::Charset,
            db_name: None,
            table: None,
            user: None,
            using_roles: Vec::new(),
            full: false,
            pattern: show_filter_like_pattern(show.filter.as_ref()),
            column: None,
            var_scope: ShowVarScope::Session,
            filter: None,
        })),
        SqlStatement::ShowCollation { filter } => Ok(Statement::Show(ShowStmt {
            kind: ShowStmtKind::Collation,
            db_name: None,
            table: None,
            user: None,
            using_roles: Vec::new(),
            full: false,
            pattern: show_filter_like_pattern(filter.as_ref()),
            column: None,
            var_scope: ShowVarScope::Session,
            filter: None,
        })),
        SqlStatement::ShowVariables {
            filter,
            global,
            session: _,
        } => Ok(Statement::Show(ShowStmt {
            kind: ShowStmtKind::Variables,
            db_name: None,
            table: None,
            user: None,
            using_roles: Vec::new(),
            full: false,
            pattern: None,
            column: None,
            var_scope: if *global {
                ShowVarScope::Global
            } else {
                ShowVarScope::Session
            },
            filter: match filter {
                Some(ShowStatementFilter::Like(pattern)) => {
                    Some(ShowVarFilter::Like(pattern.clone()))
                }
                Some(ShowStatementFilter::Where(expr)) => {
                    Some(ShowVarFilter::Where(Box::new(lower_expr(expr, ctx)?)))
                }
                // `SHOW VARIABLES` with no filter lists everything.
                None => None,
                Some(other) => {
                    return Err(Error::new(
                        ERR_UNSUPPORTED,
                        format!("SHOW VARIABLES filter {other} is not supported"),
                    ));
                }
            },
        })),
        // sqlparser reads `SHOW STATS_LOCKED` as a bare `SHOW <ident>`; TiDB's
        // `SHOW STATS_LOCKED` lists the `mysql.stats_table_locked` rows.
        SqlStatement::ShowVariable { variable }
            if variable.len() == 1 && variable[0].value.eq_ignore_ascii_case("stats_locked") =>
        {
            Ok(Statement::Show(ShowStmt {
                kind: ShowStmtKind::StatsLocked,
                db_name: None,
                table: None,
                user: None,
                using_roles: Vec::new(),
                full: false,
                pattern: None,
                column: None,
                var_scope: ShowVarScope::Session,
                filter: None,
            }))
        }
        SqlStatement::ShowColumns {
            full, show_options, ..
        } => {
            let table = show_options
                .show_in
                .as_ref()
                .and_then(|inn| inn.parent_name.as_ref())
                .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "missing table name"))?;
            Ok(Statement::Show(ShowStmt {
                kind: ShowStmtKind::Columns,
                db_name: None,
                table: Some(object_table_name(table)?),
                user: None,
                using_roles: Vec::new(),
                full: *full,
                pattern: show_like_pattern(show_options),
                column: None,
                var_scope: ShowVarScope::Session,
                filter: show_where_filter(show_options, ctx)?,
            }))
        }
        SqlStatement::ExplainTable { table_name, .. } => {
            // `EXPLAIN|DESC|DESCRIBE tbl` is plain `SHOW COLUMNS FROM tbl` in
            // TiDB (`ExplainStmt` over a `ShowStmt`); the alias is irrelevant.
            Ok(Statement::Show(ShowStmt {
                kind: ShowStmtKind::Columns,
                db_name: None,
                table: Some(object_table_name(table_name)?),
                user: None,
                using_roles: Vec::new(),
                full: false,
                pattern: None,
                column: None,
                var_scope: ShowVarScope::Session,
                filter: None,
            }))
        }
        SqlStatement::Insert(insert) => {
            let table = match &insert.table {
                TableObject::TableName(name) => object_table_name(name)?,
                other => return Err(Error::unsupported(format!("INSERT target {other}"))),
            };
            let columns = insert
                .columns
                .iter()
                .map(object_name_last)
                .collect::<Result<Vec<_>>>()?;
            let (columns, rows, select, select_set) = if !insert.assignments.is_empty() {
                let mut columns = Vec::with_capacity(insert.assignments.len());
                let mut row = Vec::with_capacity(insert.assignments.len());
                for item in &insert.assignments {
                    match &item.target {
                        AssignmentTarget::ColumnName(name) => {
                            columns.push(object_name_last(name)?);
                        }
                        AssignmentTarget::Tuple(_) => {
                            return Err(Error::unsupported("tuple INSERT SET assignment"));
                        }
                    }
                    row.push(lower_expr(&item.value, ctx)?);
                }
                (columns, vec![row], None, None)
            } else {
                match insert.source.as_deref() {
                    Some(query) => match query.body.as_ref() {
                        SetExpr::Values(values) => {
                            (columns, lower_values(values, ctx)?, None, None)
                        }
                        SetExpr::SetOperation { .. } => (
                            columns,
                            Vec::new(),
                            None,
                            Some(Box::new(lower_set_opr(query, ctx)?)),
                        ),
                        _ => (
                            columns,
                            Vec::new(),
                            Some(Box::new(lower_query(query, ctx)?)),
                            None,
                        ),
                    },
                    None => return Err(Error::unsupported("INSERT without VALUES")),
                }
            };
            let on_duplicate = match &insert.on {
                Some(OnInsert::DuplicateKeyUpdate(list)) => lower_assignments(list, ctx)?,
                Some(other) => {
                    return Err(Error::unsupported(format!("INSERT {other}")));
                }
                None => Vec::new(),
            };
            Ok(Statement::Insert(InsertStmt {
                text: insert.to_string(),
                table,
                ignore: insert.ignore,
                replace: insert.replace_into,
                partitions: insert_partition_names(insert.partitioned.as_ref())?,
                columns,
                rows,
                select,
                select_set,
                with: None,
                on_duplicate,
            }))
        }
        SqlStatement::Update(update) => lower_update(update, ctx),
        SqlStatement::Delete(delete) => lower_delete(delete, ctx),
        SqlStatement::Use(use_stmt) => {
            let name = match use_stmt {
                Use::Catalog(name)
                | Use::Schema(name)
                | Use::Database(name)
                | Use::Object(name) => object_name_last(name)?,
                other => return Err(Error::unsupported(format!("USE {other}"))),
            };
            Ok(Statement::Use(UseStmt { db_name: name }))
        }
        SqlStatement::StartTransaction {
            modes,
            statements,
            exception,
            ..
        } => {
            // Completeness wave: causal consistency / BEGIN ... END / SERIALIZABLE.
            if !statements.is_empty() || exception.is_some() {
                return Err(Error::unsupported("BEGIN block"));
            }
            let chars = txn_chars(modes)?;
            Ok(Statement::Begin(BeginStmt {
                pessimistic: false,
                isolation: chars.isolation,
                read_only: chars.read_only,
                as_of_ts: None,
            }))
        }
        SqlStatement::Set(set) => lower_set(set),
        SqlStatement::Flush {
            object_type,
            location,
            read_lock,
            ..
        } => Ok(Statement::Flush(FlushStmt {
            tp: match object_type {
                FlushType::Privileges => FlushStmtType::Privileges,
                FlushType::Tables => FlushStmtType::Tables,
                _ => FlushStmtType::Other,
            },
            no_write_to_binlog: location.is_some(),
            read_lock: *read_lock,
        })),
        SqlStatement::Commit {
            chain, modifier, ..
        } => {
            if modifier.is_some() {
                return Err(Error::unsupported("COMMIT modifier"));
            }
            Ok(Statement::Commit(CommitStmt { chain: *chain }))
        }
        SqlStatement::Rollback { chain, savepoint } => {
            if *chain && savepoint.is_some() {
                return Err(Error::unsupported("ROLLBACK AND CHAIN TO SAVEPOINT"));
            }
            Ok(Statement::Rollback(RollbackStmt {
                savepoint: savepoint.as_ref().map(|name| name.value.clone()),
                chain: *chain,
            }))
        }
        SqlStatement::Savepoint { name } => Ok(Statement::Savepoint(SavepointStmt {
            name: name.value.clone(),
        })),
        SqlStatement::ReleaseSavepoint { name } => {
            Ok(Statement::ReleaseSavepoint(ReleaseSavepointStmt {
                name: name.value.clone(),
            }))
        }
        SqlStatement::Grant(grant) => lower_grant(grant),
        SqlStatement::Revoke(revoke) => lower_revoke(revoke),
        SqlStatement::Analyze(analyze) => lower_analyze(analyze),
        SqlStatement::Kill { modifier, id } => Ok(Statement::Kill(KillStmt {
            query: matches!(modifier, Some(KillType::Query)),
            connection_id: *id,
        })),
        SqlStatement::LockTables { tables } => Ok(Statement::LockTables(LockTablesStmt {
            table_locks: tables
                .iter()
                .map(|t| {
                    Ok(TableLockItem {
                        table: TableName::new(None, t.table.value.clone()),
                        lock_type: match &t.lock_type {
                            SqlLockTableType::Read { .. } => TableLockType::Read,
                            SqlLockTableType::Write { .. } => TableLockType::Write,
                        },
                    })
                })
                .collect::<Result<Vec<_>>>()?,
        })),
        SqlStatement::UnlockTables => Ok(Statement::CleanupTableLock(CleanupTableLockStmt {
            tables: Vec::new(),
        })),
        SqlStatement::Prepare {
            name, statement, ..
        } => {
            let lowered = lower_statement(statement, ctx)?;
            let mut restore_ctx = crate::format::RestoreCtx::new();
            lowered.restore(&mut restore_ctx)?;
            Ok(Statement::Prepare(PrepareStmt {
                name: name.value.clone(),
                sql: restore_ctx.into_string(),
            }))
        }
        SqlStatement::Execute {
            name,
            using,
            parameters,
            ..
        } => {
            let name = name
                .as_ref()
                .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "missing prepared statement name"))?;
            let mut values = Vec::new();
            for expr in using.iter().map(|e| &e.expr).chain(parameters.iter()) {
                values.push(lower_expr(expr, ctx)?);
            }
            Ok(Statement::Execute(ExecuteStmt {
                name: object_name_last(name)?,
                using: values,
            }))
        }
        SqlStatement::Deallocate { name, .. } => Ok(Statement::Deallocate(DeallocateStmt {
            name: name.value.clone(),
        })),
        SqlStatement::Explain {
            analyze,
            verbose,
            query_plan,
            estimate,
            statement,
            format,
            options,
            ..
        } => {
            if *query_plan || *estimate || options.is_some() {
                return Err(Error::unsupported("EXPLAIN QUERY PLAN / ESTIMATE"));
            }
            Ok(Statement::Explain(ExplainStmt {
                analyze: *analyze,
                format: lower_explain_format(*verbose, format.as_ref())?,
                stmt: Box::new(lower_statement(statement, ctx)?),
            }))
        }
        other => Err(Error::new(
            ERR_UNSUPPORTED,
            format!("statement {other} is not available in this phase"),
        )),
    }
}

const SHOW_GRANT_MARKER: &str = "__sealdb_grant__";
const SHOW_GRANT_CURRENT_MARKER: &str = "__sealdb_grant_current__";
const SHOW_GRANT_PREFIX: &str = "__sealdb_grant_";
/// Separates the grant marker from the encoded `USING` role list.
const SHOW_GRANT_USING_MARKER: &str = "__using__";
const SHOW_CREATE_DB_SCHEMA: &str = "__sealdb_db__";
const SHOW_INDEX_SCHEMA: &str = "__sealdb_index__";
const SHOW_DDL_JOBS_SCHEMA: &str = "__sealdb_ddl_jobs__";
const SHOW_BINDINGS_SCHEMA: &str = "__sealdb_bindings__";
const SHOW_OPEN_TABLES_SCHEMA: &str = "__sealdb_open_tables__";
const SHOW_ERRORS_SCHEMA: &str = "__sealdb_errors__";
const SHOW_BUILTINS_SCHEMA: &str = "__sealdb_builtins__";
const SHOW_TABLE_STATUS_SCHEMA: &str = "__sealdb_table_status__";
const SHOW_WARNINGS_SCHEMA: &str = "__sealdb_warnings__";
const SHOW_STATS_TOPN_SCHEMA: &str = "__sealdb_stats_topn__";
const SHOW_STATS_BUCKETS_SCHEMA: &str = "__sealdb_stats_buckets__";
/// Marker schema for `SHOW TABLE <tbl> NEXT_ROW_ID` (rewritten to SHOW TABLES).
const SHOW_NEXT_ROW_ID_SCHEMA: &str = "__sealdb_next_row_id__";
const SHOW_STATS_HISTOGRAMS_SCHEMA: &str = "__sealdb_stats_histograms__";
const SHOW_ENGINES_SCHEMA: &str = "__sealdb_show_engines__";
const SHOW_MASTER_STATUS_SCHEMA: &str = "__sealdb_show_master_status__";
const SHOW_PRIVILEGES_SCHEMA: &str = "__sealdb_show_privileges__";
const RENAME_INDEX_MARKER: &str = "__sealdb_rename_index__";
const RENAME_INDEX_SEP: char = '\u{1f}';

/// sqlparser has no `ADMIN SHOW DDL JOBS`; rewrite to SHOW TABLES FROM a marker schema.
/// sqlparser MySQL dialect has no `ALTER TABLE t RENAME INDEX`. Rewrite to a
/// marked `RENAME COLUMN` that `lower_alter_spec` turns back into RenameIndex.
/// MySQL `NATIONAL CHAR` / `NATIONAL VARCHAR` (and their `CHARACTER VARYING`
/// spellings) are utf8 national character types; sqlparser's type grammar only
/// knows the plain forms, so rewrite the qualifier away (an explicit column
/// charset still wins).
fn rewrite_national_types(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            if b == b'\\' && q != b'`' {
                if let Some(ch) = sql[i..].chars().next() {
                    out.push(ch);
                    i += ch.len_utf8();
                }
            } else if b == q {
                quote = None;
            }
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if keyword_at(bytes, i, "national") {
            let j = skip_ws(bytes, i + "national".len());
            let matched: Option<(usize, &'static str)> = if keyword_at(bytes, j, "character") {
                let after = skip_ws(bytes, j + "character".len());
                if keyword_at(bytes, after, "varying") {
                    Some((skip_ws(bytes, after + "varying".len()), "varchar"))
                } else {
                    Some((j + "character".len(), "char"))
                }
            } else if keyword_at(bytes, j, "char") {
                let after = skip_ws(bytes, j + "char".len());
                if keyword_at(bytes, after, "varying") {
                    Some((skip_ws(bytes, after + "varying".len()), "varchar"))
                } else {
                    Some((j + "char".len(), "char"))
                }
            } else if keyword_at(bytes, j, "varchar") {
                Some((j + "varchar".len(), "varchar"))
            } else {
                None
            };
            if let Some((end, canonical)) = matched {
                out.push_str(canonical);
                i = end;
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// TiDB `int1`…`int4` column type aliases → the canonical MySQL names
/// sqlparser understands (a `DataType::Custom` cannot take `UNSIGNED`).
fn rewrite_integer_type_aliases(sql: &str) -> String {
    const ALIASES: [(&str, &str); 5] = [
        ("int1", "tinyint"),
        ("int2", "smallint"),
        ("int3", "mediumint"),
        ("int4", "int"),
        // `SERIAL` is MySQL's shorthand for this column definition; expanding it
        // here also creates the implicit `UNIQUE KEY <col> (<col>)`.
        ("serial", "bigint unsigned not null auto_increment unique"),
    ];
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            if b == b'\\' && q != b'`' {
                if let Some(ch) = sql[i..].chars().next() {
                    out.push(ch);
                    i += ch.len_utf8();
                }
            } else if b == q {
                quote = None;
            }
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if let Some((alias, canonical)) = ALIASES
            .iter()
            .find(|(alias, _)| keyword_at(bytes, i, alias))
        {
            out.push_str(canonical);
            i += alias.len();
            continue;
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Rewrite the infix `MOD` operator to `%`. The function form `MOD(a, b)`
/// (keyword followed by `(`) is left untouched.
fn rewrite_mod_operator(sql: &str) -> String {
    if !sql.to_ascii_lowercase().contains("mod") {
        return sql.to_string();
    }
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            if b == b'\\' && q != b'`' {
                if let Some(ch) = sql[i..].chars().next() {
                    out.push(ch);
                    i += ch.len_utf8();
                }
            } else if b == q {
                quote = None;
            }
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if keyword_at(bytes, i, "MOD") {
            let next = skip_ws(bytes, i + "MOD".len());
            let prev_is_dot_or_ident = i > 0
                && (bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b'_'
                    || bytes[i - 1] == b'.');
            if !prev_is_dot_or_ident && next < bytes.len() && bytes[next] != b'(' {
                out.push('%');
                i += "MOD".len();
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Rename the `INTERVAL(N, ...)` function call so sqlparser does not treat
/// `INTERVAL` as the interval-literal keyword.
fn rewrite_interval_function(sql: &str) -> String {
    if !sql.to_ascii_lowercase().contains("interval") {
        return sql.to_string();
    }
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 16);
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            if b == b'\\' && q != b'`' {
                if let Some(ch) = sql[i..].chars().next() {
                    out.push(ch);
                    i += ch.len_utf8();
                }
            } else if b == q {
                quote = None;
            }
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if keyword_at(bytes, i, "INTERVAL") {
            let next = skip_ws(bytes, i + "INTERVAL".len());
            if next < bytes.len() && bytes[next] == b'(' {
                out.push_str(internal::INTERVAL_FN);
                i += "INTERVAL".len();
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// `CURRENT_TIME(-1)` / `NOW(2147483647)` etc: MySQL/TiDB reject a negative or
/// oversized fractional-precision argument at parse time (1064 / 1426).
fn validate_temporal_precision_calls(sql: &str) -> Result<()> {
    const NAMES: &[(&str, &str)] = &[
        ("CURRENT_TIME", "current_time"),
        ("CURRENT_TIMESTAMP", "current_timestamp"),
        ("CURTIME", "curtime"),
        ("LOCALTIME", "localtime"),
        ("LOCALTIMESTAMP", "localtimestamp"),
        ("NOW", "now"),
        ("SYSDATE", "sysdate"),
        ("UTC_TIME", "utc_time"),
        ("UTC_TIMESTAMP", "utc_timestamp"),
    ];
    let bytes = sql.as_bytes();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            let ch = sql[i..].chars().next().unwrap();
            i += ch.len_utf8();
            if b == b'\\' && q != b'`' {
                if let Some(ch) = sql[i..].chars().next() {
                    i += ch.len_utf8();
                }
            } else if b == q {
                quote = None;
            }
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            i += 1;
            continue;
        }
        let mut matched = false;
        for (upper, lower) in NAMES {
            if keyword_at(bytes, i, upper) {
                let open = skip_ws(bytes, i + upper.len());
                if open < bytes.len() && bytes[open] == b'(' {
                    let arg_start = skip_ws(bytes, open + 1);
                    let mut j = arg_start;
                    if j < bytes.len() && bytes[j] == b'-' {
                        j += 1;
                    }
                    let digits_start = j;
                    while j < bytes.len() && bytes[j].is_ascii_digit() {
                        j += 1;
                    }
                    if j > digits_start {
                        let digits = &sql[digits_start..j];
                        let negative = arg_start < bytes.len() && bytes[arg_start] == b'-';
                        if negative {
                            if *lower == "now" {
                                return Err(Error::new(
                                    ERR_PARSE_ERROR,
                                    SYNTAX_ERROR_PREFIX.to_string(),
                                ));
                            }
                            return Err(tidb_syntax_error_span(sql, arg_start, arg_start));
                        }
                        match digits.parse::<i64>() {
                            Ok(n) if n > i64::from(i32::MAX) => {
                                return Err(Error::new(
                                    ERR_PARSE_ERROR,
                                    SYNTAX_ERROR_PREFIX.to_string(),
                                ));
                            }
                            Ok(n) if n > 6 => {
                                return Err(Error::new(
                                    ERR_TOO_BIG_PRECISION,
                                    format!(
                                        "Too-big precision {n} specified for '{lower}'. Maximum is 6."
                                    ),
                                ));
                            }
                            _ => {}
                        }
                    }
                    matched = true;
                    break;
                }
            }
        }
        if matched {
            // Advance past just this name; scanning the rest continues normally.
            let ch = sql[i..].chars().next().unwrap();
            i += ch.len_utf8();
            continue;
        }
        let ch = sql[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    Ok(())
}

/// MySQL/TiDB accept `UNSIGNED INT` as a type spelling (e.g. `CAST(x AS
/// UNSIGNED INT)`); sqlparser only recognises `UNSIGNED INTEGER`.
fn rewrite_unsigned_int_type(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 8);
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            if b == b'\\' && q != b'`' {
                if let Some(ch) = sql[i..].chars().next() {
                    out.push(ch);
                    i += ch.len_utf8();
                }
            } else if b == q {
                quote = None;
            }
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if keyword_at(bytes, i, "unsigned") || keyword_at(bytes, i, "signed") {
            let kind = if keyword_at(bytes, i, "unsigned") {
                "unsigned"
            } else {
                "signed"
            };
            let after_kind = i + kind.len();
            let int_start = skip_ws(bytes, after_kind);
            if keyword_at(bytes, int_start, "int") && int_start > after_kind {
                out.push_str(&sql[i..after_kind]);
                out.push_str(&sql[after_kind..int_start]);
                out.push_str("integer");
                i = int_start + "int".len();
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Marker comment carrying ZEROFILL through sqlparser (stripped in DDL).
const ZEROFILL_COMMENT_MARKER: &str = "__sealdb_zerofill__";

/// `INT ZEROFILL` → `INT UNSIGNED COMMENT '__sealdb_zerofill__'` (ZEROFILL
/// implies UNSIGNED in MySQL). When UNSIGNED is already present, only the
/// marker comment is injected.
/// MySQL `CHARSET(expr)` (a string function, not the `CHARACTER SET` column
/// option): sqlparser only accepts an identifier before `(` and `CHARSET` is a
/// reserved keyword, so rename the call to `internal::CHARSET_FN`.
fn rewrite_charset_function(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 16);
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            if b == b'\\' && q != b'`' {
                if let Some(ch) = sql[i..].chars().next() {
                    out.push(ch);
                    i += ch.len_utf8();
                }
            } else if b == q {
                quote = None;
            }
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if keyword_at(bytes, i, "CHARSET") {
            let next = skip_ws(bytes, i + "CHARSET".len());
            if next < bytes.len() && bytes[next] == b'(' {
                out.push_str(internal::CHARSET_FN);
                i += "CHARSET".len();
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// MySQL `CHAR(expr[, …] USING charset)`: sqlparser's function grammar has no
/// `USING` clause, so move the charset into a trailing marker argument:
/// `char(a using gbk)` → `__sealdb_char_using(a, 'gbk')`. Calls without `USING`
/// (and the `CHAR(n)` column type) are left untouched.
fn rewrite_char_using_charset(sql: &str) -> String {
    let lower = sql.to_ascii_lowercase();
    if !lower.contains("char") || !lower.contains("using") {
        return sql.to_string();
    }
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 16);
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            if b == b'\\' && q != b'`' {
                if let Some(ch) = sql[i..].chars().next() {
                    out.push(ch);
                    i += ch.len_utf8();
                }
            } else if b == q {
                quote = None;
            }
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if keyword_at(bytes, i, "CHAR") {
            let open = skip_ws(bytes, i + "CHAR".len());
            if open < bytes.len()
                && bytes[open] == b'('
                && let Some(close) = matching_paren(bytes, open)
            {
                let inner = &sql[open + 1..close];
                if let Some((expr, charset)) = split_char_using(inner) {
                    out.push_str(internal::CHAR_USING_MARKER);
                    out.push('(');
                    out.push_str(expr.trim());
                    out.push_str(", '");
                    out.push_str(&charset);
                    out.push_str("')");
                    i = close + 1;
                    continue;
                }
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Split the argument list of a `CHAR(...)` call on a top-level `USING`.
fn split_char_using(inner: &str) -> Option<(&str, String)> {
    let bytes = inner.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            i += 1;
            if b == b'\\' && q != b'`' {
                i += 1;
            } else if b == q {
                quote = None;
            }
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            i += 1;
            continue;
        }
        match b {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        if depth == 0 && keyword_at(bytes, i, "USING") {
            let start = skip_ws(bytes, i + "USING".len());
            let mut end = start;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            if end == start {
                return None;
            }
            let charset = inner[start..end].to_ascii_lowercase();
            return Some((&inner[..i], charset));
        }
        i += 1;
    }
    None
}

fn rewrite_zerofill(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            if b == b'\\' && q != b'`' {
                if let Some(ch) = sql[i..].chars().next() {
                    out.push(ch);
                    i += ch.len_utf8();
                }
            } else if b == q {
                quote = None;
            }
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if keyword_at(bytes, i, "ZEROFILL") {
            // Scan the preceding column fragment (back to `,` / `(`) for UNSIGNED.
            let frag_start = out.rfind([',', '(']).map(|p| p + 1).unwrap_or(0);
            let has_unsigned = out[frag_start..]
                .to_ascii_uppercase()
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .any(|w| w == "UNSIGNED");
            if has_unsigned {
                out.push_str(&format!("COMMENT '{ZEROFILL_COMMENT_MARKER}'"));
            } else {
                out.push_str(&format!("UNSIGNED COMMENT '{ZEROFILL_COMMENT_MARKER}'"));
            }
            i += "ZEROFILL".len();
            continue;
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Marker comment carrying the MySQL `BINARY` column attribute through
/// sqlparser (stripped in DDL).
const BINARY_ATTR_COMMENT_MARKER: &str = "__sealdb_binary_attr__";

/// `VARCHAR(10) BINARY`: the MySQL `BINARY` column attribute is not in
/// sqlparser's column grammar. Rewrite it into the marker comment; lowering
/// records it as `ColumnDef::binary_attr` so DDL switches the column to the
/// `_bin` collation of its charset (TiDB `OverwriteCollationWithBinaryFlag`).
/// Applies to `CREATE TABLE` and `ALTER TABLE` column definitions. Only the
/// attribute spelling is touched: `BINARY` as a type (`BINARY(1)`), `CHARSET
/// binary`, `COLLATE binary`, `CAST(… AS BINARY)` and the unary operator all
/// stay.
fn rewrite_binary_column_attribute(sql: &str) -> String {
    let trimmed = sql.trim_start();
    let bytes_all = trimmed.as_bytes();
    if !keyword_at(bytes_all, 0, "CREATE") && !keyword_at(bytes_all, 0, "ALTER") {
        return sql.to_string();
    }
    if find_keyword(trimmed, "TABLE").is_none() {
        return sql.to_string();
    }
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 16);
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            if b == b'\\' && q != b'`' {
                if let Some(ch) = sql[i..].chars().next() {
                    out.push(ch);
                    i += ch.len_utf8();
                }
            } else if b == q {
                quote = None;
            }
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if keyword_at(bytes, i, "BINARY") {
            let prev = out.trim_end().as_bytes().last().copied();
            let next = skip_ws(bytes, i + "BINARY".len());
            let next_byte = bytes.get(next).copied();
            // `varchar(10) binary` is the attribute; `a binary(1)` is a type.
            if prev == Some(b')') && next_byte != Some(b'(') {
                out.push_str(&format!("COMMENT '{BINARY_ATTR_COMMENT_MARKER}'"));
                i += "BINARY".len();
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Find `keyword` outside quotes, returning its byte offset.
fn find_keyword(sql: &str, keyword: &str) -> Option<usize> {
    let bytes = sql.as_bytes();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && q != b'`' {
                i += 1;
            } else if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            i += 1;
            continue;
        }
        if keyword_at(bytes, i, keyword) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// TiDB `REAL(M,D)` behaves like `DOUBLE(M,D)`, but sqlparser's `REAL` takes
/// no precision list. Rewrite only the parenthesised spelling, so a bare `REAL`
/// column and identifiers named `real` keep working.
fn rewrite_real_type_precision(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            if b == b'\\' && q != b'`' {
                if let Some(ch) = sql[i..].chars().next() {
                    out.push(ch);
                    i += ch.len_utf8();
                }
            } else if b == q {
                quote = None;
            }
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if keyword_at(bytes, i, "real") {
            let mut j = i + 4;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'(' {
                out.push_str("double");
                i = j;
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// MySQL column option `a varchar(255) CHARSET gbk` → `CHARACTER SET gbk`
/// (sqlparser's column option spelling). A table option keeps its `=` form.
/// Identifier byte, used to tell a type keyword from part of a longer word.
fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// MySQL binary literal `0b101` → `X'05'`: the bit string is a binary string
/// left-padded to whole bytes, which the hex literal spells exactly. sqlparser
/// only tokenizes `0x…` numerics, so `0b101` would otherwise reach the planner
/// as a column name.
fn rewrite_mysql_bit_literals(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            let quote = bytes[i];
            out.push(quote as char);
            i += 1;
            while i < bytes.len() {
                let ch = sql[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                if ch == quote as char {
                    break;
                }
            }
            continue;
        }
        let ident_before = i > 0 && is_ident_char(bytes[i - 1]);
        if !ident_before && bytes[i] == b'0' && matches!(bytes.get(i + 1), Some(b'b') | Some(b'B'))
        {
            let start = i + 2;
            let mut end = start;
            while end < bytes.len() && matches!(bytes[end], b'0' | b'1') {
                end += 1;
            }
            if end > start && !is_ident_char(bytes.get(end).copied().unwrap_or(b' ')) {
                let bits = &sql[start..end];
                if let Some(hex) = bit_string_hex(bits) {
                    out.push_str("X'");
                    out.push_str(&hex);
                    out.push('\'');
                    i = end;
                    continue;
                }
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// `0100` → `"04"` (left-pad to whole bytes, then one hex pair per byte).
fn bit_string_hex(bits: &str) -> Option<String> {
    if bits.len() > 128 {
        return None;
    }
    let pad = (8 - bits.len() % 8) % 8;
    let mut hex = String::with_capacity((bits.len() + pad) / 4);
    let mut nibble = 0u8;
    let mut count = 0;
    for bit in std::iter::repeat_n('0', pad).chain(bits.chars()) {
        nibble = (nibble << 1) | u8::from(bit == '1');
        count += 1;
        if count == 4 {
            hex.push(char::from_digit(u32::from(nibble), 16)?);
            nibble = 0;
            count = 0;
        }
    }
    Some(hex)
}

/// Rewrite `enum(b'10101')` / `set(0b101)` members: TiDB treats the bit
/// literal as its binary byte sequence (a raw string), while sqlparser's type
/// grammar only accepts string literals inside the member list.
fn rewrite_enum_set_bit_members(sql: &str) -> String {
    let lower = sql.to_ascii_lowercase();
    if !lower.contains("enum(") && !lower.contains("set(") {
        return sql.to_string();
    }
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            let quote = bytes[i];
            out.push(quote as char);
            i += 1;
            while i < bytes.len() {
                let ch = sql[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                if ch == quote as char {
                    break;
                }
            }
            continue;
        }
        let kind_len = if (bytes[i] == b'e' || bytes[i] == b'E')
            && (i == 0 || !is_ident_char(bytes[i - 1]))
            && lower[i..].starts_with("enum")
        {
            4
        } else if (bytes[i] == b's' || bytes[i] == b'S')
            && (i == 0 || !is_ident_char(bytes[i - 1]))
            && lower[i..].starts_with("set")
        {
            3
        } else {
            0
        };
        if kind_len > 0 {
            let mut open = i + kind_len;
            while open < bytes.len() && bytes[open].is_ascii_whitespace() {
                open += 1;
            }
            if open < bytes.len()
                && bytes[open] == b'('
                && !is_ident_char(bytes.get(i + kind_len).copied().unwrap_or(b' '))
                && let Some(close) = enum_member_paren(bytes, open)
            {
                out.push_str(&sql[i..=open]);
                out.push_str(&rewrite_bit_literal_members(&sql[open + 1..close]));
                out.push(')');
                i = close + 1;
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Index of the `)` matching the `(` at `open`, skipping quoted literals.
fn enum_member_paren(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' | b'`' => {
                let quote = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' && quote != b'`' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == quote {
                        break;
                    }
                    i += 1;
                }
            }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Rewrite the bit literals (`b'10101'`, `0b101`) inside an ENUM/SET member
/// list to the string literal holding their binary bytes.
fn rewrite_bit_literal_members(list: &str) -> String {
    let bytes = list.as_bytes();
    let mut out = String::with_capacity(list.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            let quote = bytes[i];
            out.push(quote as char);
            i += 1;
            while i < bytes.len() {
                let ch = list[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                if ch == quote as char {
                    break;
                }
            }
            continue;
        }
        let ident_before = i > 0 && is_ident_char(bytes[i - 1]);
        if !ident_before
            && (bytes[i] == b'b' || bytes[i] == b'B')
            && bytes.get(i + 1) == Some(&b'\'')
        {
            let start = i + 2;
            let mut end = start;
            while end < bytes.len() && (bytes[end] == b'0' || bytes[end] == b'1') {
                end += 1;
            }
            if end > start
                && bytes.get(end) == Some(&b'\'')
                && let Some(literal) = bit_member_bytes(&list[start..end])
            {
                out.push_str(&literal);
                i = end + 1;
                continue;
            }
        }
        if !ident_before && bytes[i] == b'0' && matches!(bytes.get(i + 1), Some(b'b') | Some(b'B'))
        {
            let start = i + 2;
            let mut end = start;
            while end < bytes.len() && (bytes[end] == b'0' || bytes[end] == b'1') {
                end += 1;
            }
            if end > start
                && !is_ident_char(bytes.get(end).copied().unwrap_or(b' '))
                && let Some(literal) = bit_member_bytes(&list[start..end])
            {
                out.push_str(&literal);
                i = end;
                continue;
            }
        }
        // `0x61` / `X'61'`: TiDB treats a hex literal member as its byte
        // sequence, the same as a bit literal.
        if !ident_before && bytes[i] == b'0' && matches!(bytes.get(i + 1), Some(b'x') | Some(b'X'))
        {
            let start = i + 2;
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_hexdigit() {
                end += 1;
            }
            if end > start
                && !is_ident_char(bytes.get(end).copied().unwrap_or(b' '))
                && let Some(literal) = hex_member_bytes(&list[start..end])
            {
                out.push_str(&literal);
                i = end;
                continue;
            }
        }
        if !ident_before
            && (bytes[i] == b'x' || bytes[i] == b'X')
            && bytes.get(i + 1) == Some(&b'\'')
        {
            let start = i + 2;
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_hexdigit() {
                end += 1;
            }
            if end > start
                && bytes.get(end) == Some(&b'\'')
                && let Some(literal) = hex_member_bytes(&list[start..end])
            {
                out.push_str(&literal);
                i = end + 1;
                continue;
            }
        }
        let ch = list[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Leading marker of an ENUM/SET member rewritten from a binary literal
/// (`0xBAEC`, `b'101'`). The member's quoted literal holds the raw bytes as
/// Latin-1 characters; `ddl` decodes them from the column charset to UTF-8
/// (TiDB `decodeEnumSetBinaryLiteralToUTF8`) and drops the marker. The marker
/// is private-use and cannot collide with a byte (all bytes are ≤ `U+00FF`).
pub const BINARY_ELEM_MARKER: char = '\u{E000}';

/// `b'10101'` → `'\x15'` spelled as a quoted literal of the byte characters.
fn bit_member_bytes(bits: &str) -> Option<String> {
    let bit_len = bits.len();
    let byte_len = bit_len.div_ceil(8).max(1);
    if byte_len > 16 {
        return None;
    }
    let mut value: u128 = 0;
    for bit in bits.bytes() {
        value = (value << 1) | u128::from(bit == b'1');
    }
    let mut out = String::from("'");
    out.push(BINARY_ELEM_MARKER);
    for index in (0..byte_len).rev() {
        let byte = (value >> (index * 8)) as u8;
        match byte {
            b'\'' => out.push_str("''"),
            b'\\' => out.push_str("\\\\"),
            _ => out.push(byte as char),
        }
    }
    out.push('\'');
    Some(out)
}

/// `0x61` / `X'61'` → a quoted literal holding the hex digits' bytes.
fn hex_member_bytes(hex: &str) -> Option<String> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut out = String::from("'");
    out.push(BINARY_ELEM_MARKER);
    let digits = hex.as_bytes();
    for pair in digits.chunks(2) {
        let text = std::str::from_utf8(pair).ok()?;
        let byte = u8::from_str_radix(text, 16).ok()?;
        match byte {
            b'\'' => out.push_str("''"),
            b'\\' => out.push_str("\\\\"),
            _ => out.push(byte as char),
        }
    }
    out.push('\'');
    Some(out)
}

/// `ALTER TABLE t COMMENT [=] '<text>'`: MySQL's grammar has no sqlparser
/// equivalent, so rewrite it to the `SET (…)` form and recover the text in the
/// lowering step.
/// TiDB `TYPE HYPO` index DDL and `SET HYPO TIFLASH REPLICA` are not in
/// sqlparser's grammar. Carry the flags through internal markers:
/// `CREATE INDEX … TYPE HYPO` appends an index COMMENT marker recovered by
/// `index_def_hypo`; `DROP HYPO INDEX` drops the `HYPO` keyword; and
/// `ALTER TABLE … SET HYPO TIFLASH REPLICA n` becomes the `SET (...)` marker
/// recovered in `lower_alter_table_spec`.
fn rewrite_hypo_ddl(sql: &str) -> String {
    let trimmed = sql.trim();
    let body = trimmed.strip_suffix(';').unwrap_or(trimmed).trim_end();
    if body
        .get(..11)
        .is_some_and(|p| p.eq_ignore_ascii_case("alter table"))
    {
        let rest = body[11..].trim_start();
        let Some((table, after_table)) = split_table_token(rest) else {
            return sql.to_string();
        };
        let tail = after_table.trim();
        let bytes = tail.as_bytes();
        let mut pos = skip_ws(bytes, 0);
        for kw in ["SET", "HYPO", "TIFLASH", "REPLICA"] {
            if !keyword_at(bytes, pos, kw) {
                return sql.to_string();
            }
            pos = skip_ws(bytes, pos + kw.len());
        }
        let num_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        if pos == num_start || skip_ws(bytes, pos) != bytes.len() {
            return sql.to_string();
        }
        let count: u8 = match tail[num_start..pos].parse() {
            Ok(v) => v,
            Err(_) => return sql.to_string(),
        };
        return format!("ALTER TABLE {table} SET (sealdb_hypo_tiflash_replica = {count})");
    }
    if body
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("drop "))
    {
        let bytes = body.as_bytes();
        let after_drop = skip_ws(bytes, "DROP".len());
        if keyword_at(bytes, after_drop, "HYPO") {
            let hypo_start = after_drop;
            let after_hypo = skip_ws(bytes, hypo_start + "HYPO".len());
            if keyword_at(bytes, after_hypo, "INDEX") {
                return format!("{}{}", &body[..hypo_start], &body[after_hypo..]);
            }
        }
        return sql.to_string();
    }
    if body
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case("create"))
    {
        let lower = body.to_ascii_lowercase();
        let bytes = lower.as_bytes();
        // Find `type` followed by `hypo` as standalone words.
        let mut from = 0;
        while let Some(rel) = lower[from..].find("type") {
            let at = from + rel;
            from = at + 4;
            let prev_ok = at == 0 || !is_ident_char(bytes[at - 1]);
            let after_type = skip_ws(bytes, at + 4);
            let next_ok = !bytes.get(at + 4).is_some_and(|b| is_ident_char(*b));
            if !(prev_ok && next_ok && keyword_at(bytes, after_type, "HYPO")) {
                continue;
            }
            let after_hypo = skip_ws(bytes, after_type + 4);
            if bytes.get(after_type + 4).is_some_and(|b| is_ident_char(*b)) {
                continue;
            }
            if !(lower.starts_with("create index")
                || lower.starts_with("create unique index")
                || lower.starts_with("create fulltext index")
                || lower.starts_with("create spatial index"))
            {
                continue;
            }
            let mut rewritten = format!("{}{}", &body[..at], &body[after_hypo..]);
            rewritten = rewritten.trim_end().to_string();
            rewritten.push_str(" COMMENT '");
            rewritten.push_str(HYPO_INDEX_MARKER);
            rewritten.push('\'');
            return rewritten;
        }
        return sql.to_string();
    }
    sql.to_string()
}

fn rewrite_alter_table_comment(sql: &str) -> String {
    let body = sql.trim();
    let body = body.strip_suffix(';').unwrap_or(body);
    if !body
        .get(..11)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("alter table"))
    {
        return sql.to_string();
    }
    let mut rest = body[11..].trim_start();
    let Some((table, after_table)) = split_table_token(rest) else {
        return sql.to_string();
    };
    rest = after_table.trim_start();
    if !rest
        .get(..7)
        .is_some_and(|word| word.eq_ignore_ascii_case("comment"))
        || rest.as_bytes().get(7).is_some_and(|b| is_ident_char(*b))
    {
        return sql.to_string();
    }
    rest = rest[7..].trim_start();
    if let Some(after_eq) = rest.strip_prefix('=') {
        rest = after_eq.trim_start();
    }
    if !rest.starts_with('\'') {
        return sql.to_string();
    }
    let rb = rest.as_bytes();
    let mut j = 1;
    let mut end = None;
    while j < rb.len() {
        if rb[j] == b'\'' {
            if rb.get(j + 1) == Some(&b'\'') {
                j += 2;
                continue;
            }
            end = Some(j + 1);
            break;
        }
        j += 1;
    }
    let Some(end) = end else {
        return sql.to_string();
    };
    if !rest[end..].trim().is_empty() {
        return sql.to_string();
    }
    format!(
        "ALTER TABLE {table} SET (sealdb_table_comment = {})",
        &rest[..end]
    )
}

/// Rewrite table options mixed into an `ALTER TABLE` spec list
/// (`MODIFY COLUMN …, COMMENT = 'x', CHARSET = utf8mb4`) into the internal
/// `SET (sealdb_alter_option_…)` marker the lowering step turns back into
/// `AlterTableSpec::TableOption`. Whole-option statements were already pulled
/// out by `extract_alter_partitions`, so only mixed lists reach here.
fn rewrite_alter_table_mixed_options(sql: &str) -> String {
    let trimmed = sql.trim();
    let body = trimmed.strip_suffix(';').unwrap_or(trimmed);
    if !body
        .get(..11)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("alter table"))
    {
        return sql.to_string();
    }
    let rest = body[11..].trim_start();
    let Some((table, after_table)) = split_table_token(rest) else {
        return sql.to_string();
    };
    let specs = after_table.trim_start();
    let ranges = split_top_level_ranges_quoted(specs);
    if ranges.len() < 2 {
        return sql.to_string();
    }
    let mut changed = false;
    let mut parts: Vec<String> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        let item = &specs[start..end];
        if let Some(options) = parse_alter_table_options(item) {
            changed = true;
            for (name, value) in options {
                let key = format!("sealdb_alter_option_{}", name.to_ascii_lowercase());
                let escaped = value.replace('\\', "\\\\").replace('\'', "''");
                parts.push(format!("SET ({key} = '{escaped}')"));
            }
        } else {
            parts.push(item.trim().to_string());
        }
    }
    if !changed {
        return sql.to_string();
    }
    format!("ALTER TABLE {table} {}", parts.join(", "))
}

/// Byte ranges of a comma-separated spec list, ignoring commas inside
/// parentheses and inside quoted strings/identifiers (a table comment may
/// contain any of them).
fn split_top_level_ranges_quoted(body: &str) -> Vec<(usize, usize)> {
    let bytes = body.as_bytes();
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && q != b'`' {
                i += 2;
                continue;
            }
            if b == q {
                if bytes.get(i + 1) == Some(&q) {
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
            b'(' => depth += 1,
            b')' => depth -= 1,
            b',' if depth == 0 => {
                out.push((start, i));
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < bytes.len() && !body[start..].trim().is_empty() {
        out.push((start, bytes.len()));
    }
    out
}

/// Reads a possibly backtick-quoted `[db.]table` token off the front of `s`.
fn split_table_token(s: &str) -> Option<(&str, &str)> {
    let b = s.as_bytes();
    let mut i = 0;
    loop {
        if i >= b.len() {
            return None;
        }
        if b[i] == b'`' {
            i += 1;
            while i < b.len() && b[i] != b'`' {
                i += 1;
            }
            if i >= b.len() {
                return None;
            }
            i += 1;
        } else {
            while i < b.len() && (is_ident_char(b[i]) || b[i] == b'$') {
                i += 1;
            }
        }
        if b.get(i) == Some(&b'.') {
            i += 1;
            continue;
        }
        break;
    }
    Some((&s[..i], &s[i..]))
}

/// Rewrite `COMMENT "text"` to a single-quoted literal: Without `ANSI_QUOTES`
/// MySQL reads `"text"` as a string, while sqlparser's column option only
/// accepts `'text'`.
fn rewrite_comment_double_quotes(sql: &str) -> String {
    if !sql.contains('"') {
        return sql.to_string();
    }
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < bytes.len() {
        // Copy quoted literals/identifiers verbatim so their contents are safe.
        if bytes[i] == b'\'' || bytes[i] == b'`' {
            let quote = bytes[i];
            out.push(quote as char);
            i += 1;
            while i < bytes.len() {
                let ch = sql[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                if ch == quote as char {
                    break;
                }
            }
            continue;
        }
        if bytes[i] == b'"' {
            // An unconverted double-quoted token outside COMMENT: copy as is.
            let start = i;
            i += 1;
            while i < bytes.len() {
                let ch = sql[i..].chars().next().unwrap();
                i += ch.len_utf8();
                if ch == '"' {
                    break;
                }
            }
            out.push_str(&sql[start..i]);
            continue;
        }
        if (bytes[i] == b'c' || bytes[i] == b'C')
            && (i == 0 || !is_ident_char(bytes[i - 1]))
            && sql
                .get(i..i + 7)
                .is_some_and(|s| s.eq_ignore_ascii_case("comment"))
            && !is_ident_char(bytes.get(i + 7).copied().unwrap_or(b' '))
        {
            let mut j = i + 7;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'"' {
                out.push_str(&sql[i..j]);
                out.push('\'');
                j += 1;
                while j < bytes.len() {
                    let ch = sql[j..].chars().next().unwrap();
                    j += ch.len_utf8();
                    if ch == '"' {
                        break;
                    }
                    if ch == '\'' {
                        out.push('\'');
                    }
                    out.push(ch);
                }
                out.push('\'');
                i = j;
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Rewrite `ENUM("a", "b")` / `SET("a", "b")` members to single-quoted
/// literals. Outside `ANSI_QUOTES`, MySQL reads `"…"` as a string, while
/// sqlparser's type grammar only accepts `'…'`.
fn rewrite_enum_set_double_quotes(sql: &str) -> String {
    if !sql.contains('"') {
        return sql.to_string();
    }
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < bytes.len() {
        // Copy quoted literals verbatim so their contents are never touched.
        if bytes[i] == b'\'' || bytes[i] == b'`' {
            let quote = bytes[i];
            out.push(quote as char);
            i += 1;
            while i < bytes.len() {
                let ch = sql[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                if ch == quote as char {
                    break;
                }
            }
            continue;
        }
        if (bytes[i] == b'e' || bytes[i] == b'E' || bytes[i] == b's' || bytes[i] == b'S')
            && (i == 0 || !is_ident_char(bytes[i - 1]))
            && sql[i..].len() >= 3
        {
            let rest = sql[i..].to_ascii_lowercase();
            let kind_len = if rest.starts_with("enum") {
                4
            } else if rest.starts_with("set") {
                3
            } else {
                0
            };
            let after = i + kind_len;
            if kind_len > 0
                && after < bytes.len()
                && !is_ident_char(bytes.get(after).copied().unwrap_or(b' '))
            {
                // Only a parenthesised member list is a type declaration.
                let mut j = after;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'(' {
                    out.push_str(&sql[i..j + 1]);
                    j += 1;
                    let mut depth = 1usize;
                    while j < bytes.len() && depth > 0 {
                        let c = bytes[j];
                        if c == b'(' {
                            depth += 1;
                            out.push('(');
                            j += 1;
                        } else if c == b')' {
                            depth -= 1;
                            out.push(')');
                            j += 1;
                        } else if c == b'\'' {
                            // A single-quoted member is already valid; copy it
                            // verbatim (`'{"k1": "value"}'` keeps its quotes).
                            out.push('\'');
                            j += 1;
                            while j < bytes.len() {
                                let ch = sql[j..].chars().next().unwrap();
                                out.push(ch);
                                j += ch.len_utf8();
                                if ch == '\'' {
                                    if bytes.get(j) == Some(&b'\'') {
                                        out.push('\'');
                                        j += 1;
                                        continue;
                                    }
                                    break;
                                }
                            }
                        } else if c == b'"' {
                            // `""` inside a double-quoted member is an escaped quote.
                            if bytes.get(j + 1) == Some(&b'"') {
                                out.push_str("''");
                                j += 2;
                            } else {
                                out.push('\'');
                                j += 1;
                            }
                        } else {
                            let ch = sql[j..].chars().next().unwrap();
                            out.push(ch);
                            j += ch.len_utf8();
                        }
                    }
                    i = j;
                    continue;
                }
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn rewrite_mysql_column_charset(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            if b == b'\\' && q != b'`' {
                if let Some(ch) = sql[i..].chars().next() {
                    out.push(ch);
                    i += ch.len_utf8();
                }
            } else if b == q {
                quote = None;
            }
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if keyword_at(bytes, i, "charset") {
            let after = skip_ws(bytes, i + "charset".len());
            // `CHARSET(expr)` is the string function, not the column option.
            if after < bytes.len() && bytes[after] != b'=' && bytes[after] != b'(' {
                out.push_str("CHARACTER SET");
                i += "charset".len();
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Private separator joining the parts of a `[db.]table.column` name written in
/// a `CREATE TABLE` column definition or `ALTER TABLE … MODIFY/CHANGE COLUMN`.
/// DDL splits on it to reproduce TiDB's `checkContainDotColumn` errors
/// (1102 / 1103) using the resolved target schema and table.
pub const QUALIFIED_COLUMN_SEP: char = '\u{1}';

/// TiDB accepts `db.table.column` / `table.column` as a column name in
/// `CREATE TABLE` and `ALTER TABLE … MODIFY/CHANGE`; sqlparser's grammar takes
/// a single identifier there, so join the dotted parts into one quoted
/// identifier and let DDL validate the namespace.
fn rewrite_qualified_column_names(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(end) = skip_comment_or_literal(bytes, i) {
            i = end;
            continue;
        }
        if keyword_at(bytes, i, "CREATE")
            && let Some(end) = scan_create_table_column_names(bytes, i, &mut edits)
        {
            i = end;
            continue;
        } else if keyword_at(bytes, i, "ALTER")
            && let Some(end) = scan_alter_table_column_names(bytes, i, &mut edits)
        {
            i = end;
            continue;
        }
        i += 1;
    }
    if edits.is_empty() {
        return sql.to_string();
    }
    let mut out = String::with_capacity(sql.len() + edits.len() * 4);
    let mut cursor = 0usize;
    for (start, end, replacement) in edits {
        if start < cursor {
            continue;
        }
        out.push_str(&sql[cursor..start]);
        out.push_str(&replacement);
        cursor = end;
    }
    out.push_str(&sql[cursor..]);
    out
}

/// Read a dotted identifier chain starting at `start`.
fn read_name_chain(bytes: &[u8], start: usize) -> Option<(usize, usize, Vec<String>)> {
    let mut parts = Vec::new();
    let mut i = start;
    loop {
        let (name, after) = read_ident(bytes, i);
        if name.is_empty() {
            return None;
        }
        parts.push(name);
        let dot = skip_ws_and_comments(bytes, after);
        if dot < bytes.len() && bytes[dot] == b'.' {
            let next = skip_ws_and_comments(bytes, dot + 1);
            if next >= bytes.len()
                || !(bytes[next].is_ascii_alphanumeric()
                    || bytes[next] == b'_'
                    || matches!(bytes[next], b'`' | b'\'' | b'"'))
            {
                return None;
            }
            i = next;
            continue;
        }
        return Some((start, after, parts));
    }
}

/// Record an edit collapsing a multi-part name; no edit for a plain identifier.
fn note_name_chain(
    bytes: &[u8],
    start: usize,
    edits: &mut Vec<(usize, usize, String)>,
) -> Option<usize> {
    let (begin, end, parts) = read_name_chain(bytes, start)?;
    if parts.len() < 2 {
        return Some(end);
    }
    let joined = parts.join(&QUALIFIED_COLUMN_SEP.to_string());
    edits.push((begin, end, format!("`{joined}`")));
    Some(end)
}

/// Is this the first word of a table-level constraint inside a column list?
fn is_column_list_constraint(bytes: &[u8], i: usize) -> bool {
    [
        "PRIMARY",
        "UNIQUE",
        "KEY",
        "INDEX",
        "CONSTRAINT",
        "FOREIGN",
        "CHECK",
        "FULLTEXT",
        "SPATIAL",
        "LIKE",
    ]
    .iter()
    .any(|kw| keyword_at(bytes, i, kw))
}

/// Scan a `CREATE TABLE` statement, rewriting qualified column names inside its
/// column list. Returns the position after the list, or `None` if this is not a
/// `CREATE TABLE` with a column list.
fn scan_create_table_column_names(
    bytes: &[u8],
    create_at: usize,
    edits: &mut Vec<(usize, usize, String)>,
) -> Option<usize> {
    let mut i = skip_ws_and_comments(bytes, create_at + "CREATE".len());
    if keyword_at(bytes, i, "OR") {
        i = skip_ws_and_comments(bytes, i + "OR".len());
        if !keyword_at(bytes, i, "REPLACE") {
            return None;
        }
        i = skip_ws_and_comments(bytes, i + "REPLACE".len());
    }
    if keyword_at(bytes, i, "TEMPORARY") {
        i = skip_ws_and_comments(bytes, i + "TEMPORARY".len());
    }
    if !keyword_at(bytes, i, "TABLE") {
        return None;
    }
    i = skip_ws_and_comments(bytes, i + "TABLE".len());
    if keyword_at(bytes, i, "IF") {
        i = skip_ws_and_comments(bytes, i + "IF".len());
        if keyword_at(bytes, i, "NOT") {
            i = skip_ws_and_comments(bytes, i + "NOT".len());
        }
        if !keyword_at(bytes, i, "EXISTS") {
            return None;
        }
        i = skip_ws_and_comments(bytes, i + "EXISTS".len());
    }
    let (_, after_table, _) = read_name_chain(bytes, i)?;
    i = skip_ws_and_comments(bytes, after_table);
    if i >= bytes.len() || bytes[i] != b'(' {
        return None;
    }
    let mut depth = 0usize;
    let mut at_def_start = true;
    while i < bytes.len() {
        if let Some(end) = skip_comment_or_literal(bytes, i) {
            i = end;
            continue;
        }
        let b = bytes[i];
        if b == b'(' {
            depth += 1;
            i += 1;
            if depth > 1 {
                at_def_start = false;
            }
            continue;
        }
        if b == b')' {
            depth = depth.saturating_sub(1);
            i += 1;
            if depth == 0 {
                return Some(i);
            }
            at_def_start = false;
            continue;
        }
        if depth == 1 && b == b',' {
            at_def_start = true;
            i += 1;
            continue;
        }
        if depth == 1 && at_def_start {
            let start = skip_ws_and_comments(bytes, i);
            if start != i {
                i = start;
                continue;
            }
            at_def_start = false;
            if !is_column_list_constraint(bytes, i)
                && let Some(end) = note_name_chain(bytes, i, edits)
            {
                i = end;
                continue;
            }
        }
        i += 1;
    }
    None
}

/// Scan an `ALTER TABLE` statement, rewriting qualified names after
/// `MODIFY [COLUMN]` / `CHANGE [COLUMN]`. Returns the end of the statement.
fn scan_alter_table_column_names(
    bytes: &[u8],
    alter_at: usize,
    edits: &mut Vec<(usize, usize, String)>,
) -> Option<usize> {
    let mut i = skip_ws_and_comments(bytes, alter_at + "ALTER".len());
    if !keyword_at(bytes, i, "TABLE") {
        return None;
    }
    i = skip_ws_and_comments(bytes, i + "TABLE".len());
    let (_, after_table, _) = read_name_chain(bytes, i)?;
    i = after_table;
    let mut depth = 0usize;
    while i < bytes.len() {
        if let Some(end) = skip_comment_or_literal(bytes, i) {
            i = end;
            continue;
        }
        match bytes[i] {
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b';' if depth == 0 => return Some(i + 1),
            _ => {
                if depth == 0 && keyword_at(bytes, i, "MODIFY") {
                    let mut j = skip_ws_and_comments(bytes, i + "MODIFY".len());
                    if keyword_at(bytes, j, "COLUMN") {
                        j = skip_ws_and_comments(bytes, j + "COLUMN".len());
                    }
                    if let Some(end) = note_name_chain(bytes, j, edits) {
                        i = end;
                        continue;
                    }
                } else if depth == 0 && keyword_at(bytes, i, "CHANGE") {
                    let mut j = skip_ws_and_comments(bytes, i + "CHANGE".len());
                    if keyword_at(bytes, j, "COLUMN") {
                        j = skip_ws_and_comments(bytes, j + "COLUMN".len());
                    }
                    if let Some(end) = note_name_chain(bytes, j, edits) {
                        let next = skip_ws_and_comments(bytes, end);
                        if let Some(end) = note_name_chain(bytes, next, edits) {
                            i = end;
                            continue;
                        }
                        i = next;
                        continue;
                    }
                }
                i += 1;
            }
        }
    }
    Some(i)
}

fn rewrite_rename_index(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 24);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "RENAME") {
            let after_rename = skip_ws(bytes, i + "RENAME".len());
            // TiDB accepts both `RENAME INDEX` and its `RENAME KEY` synonym.
            let index_end = if keyword_at(bytes, after_rename, "INDEX") {
                after_rename + "INDEX".len()
            } else if keyword_at(bytes, after_rename, "KEY") {
                after_rename + "KEY".len()
            } else {
                after_rename
            };
            if index_end != after_rename {
                let after_index = skip_ws(bytes, index_end);
                let (old_name, after_old) = read_ident(bytes, after_index);
                let after_old = skip_ws(bytes, after_old);
                if keyword_at(bytes, after_old, "TO") {
                    let after_to = skip_ws(bytes, after_old + "TO".len());
                    let (new_name, after_new) = read_ident(bytes, after_to);
                    if !old_name.is_empty() && !new_name.is_empty() {
                        out.push_str("RENAME COLUMN `");
                        out.push_str(RENAME_INDEX_MARKER);
                        out.push_str("` TO `");
                        out.push_str(&escape_backticks(&old_name));
                        out.push(RENAME_INDEX_SEP);
                        out.push_str(&escape_backticks(&new_name));
                        out.push('`');
                        i = after_new;
                        continue;
                    }
                }
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

const NONCLUSTERED_MARKER: &str = "__sealdb_nonclustered__";
const CLUSTERED_MARKER: &str = "__sealdb_clustered__";
/// `AUTO_RANDOM[(shard_bits…)]` column option, rewritten to a `COMMENT`
/// marker because sqlparser has no grammar for it.
const AUTO_RANDOM_MARKER_PREFIX: &str = "__sealdb_auto_random_";
/// TiDB default shard bits for a bare `AUTO_RANDOM`.
const DEFAULT_AUTO_RANDOM_SHARD_BITS: u32 = 5;

/// Expand TiDB `/*T![auto_rand] AUTO_RANDOM … */` column options into bare
/// `AUTO_RANDOM` syntax so the option rewrite below sees them.
fn expand_tidb_auto_random_comments(sql: &str) -> String {
    const PREFIX: &str = "/*T![auto_rand]";
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            let q = bytes[i];
            out.push(q as char);
            i += 1;
            while i < bytes.len() {
                if bytes[i] == q {
                    out.push(q as char);
                    i += 1;
                    break;
                }
                let ch = sql[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            if sql[i..]
                .get(..PREFIX.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(PREFIX))
                && let Some(rel_end) = sql[i + PREFIX.len()..].find("*/")
            {
                let end = i + PREFIX.len() + rel_end;
                let body = sql[i + PREFIX.len()..end].trim();
                out.push(' ');
                out.push_str(body);
                out.push(' ');
                i = end + 2;
                continue;
            }
            let start = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push_str(&sql[start..i]);
            continue;
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Rewrite TiDB `AUTO_RANDOM[(shard_bits[, range_bits])]` column options into
/// `COMMENT '__sealdb_auto_random_<shard_bits>__'`. The range bits only bound
/// the allocator's increment range and are ignored by the storage layer.
fn rewrite_auto_random_option(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut i = 0;
    while i < bytes.len() {
        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            let q = bytes[i];
            out.push(q as char);
            i += 1;
            while i < bytes.len() {
                if bytes[i] == q {
                    out.push(q as char);
                    i += 1;
                    break;
                }
                i = push_sql_char(&mut out, sql, i);
            }
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push_str(&sql[start..i]);
            continue;
        }
        if keyword_at(bytes, i, "AUTO_RANDOM") {
            let mut j = skip_ws(bytes, i + "AUTO_RANDOM".len());
            let mut bits = DEFAULT_AUTO_RANDOM_SHARD_BITS;
            let mut range: Option<u32> = None;
            if j < bytes.len()
                && bytes[j] == b'('
                && let Some(close) = matching_paren(bytes, j)
            {
                let mut parts = sql[j + 1..close].split(',');
                if let Some(first) = parts.next()
                    && let Ok(n) = first.trim().parse::<u32>()
                {
                    bits = n;
                }
                if let Some(second) = parts.next()
                    && let Ok(n) = second.trim().parse::<u32>()
                {
                    range = Some(n);
                }
                j = close + 1;
            }
            out.push_str("COMMENT '");
            out.push_str(AUTO_RANDOM_MARKER_PREFIX);
            out.push_str(&bits.to_string());
            if let Some(range) = range {
                out.push('_');
                out.push_str(&range.to_string());
            }
            out.push_str("__'");
            i = j;
            continue;
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

/// Decode an `AUTO_RANDOM` marker comment into `(shard_bits, range_bits)`;
/// the range is absent when the clause only spelled the shard bits.
fn parse_auto_random_marker(comment: &str) -> Option<(u32, Option<u32>)> {
    let rest = comment
        .strip_prefix(AUTO_RANDOM_MARKER_PREFIX)?
        .strip_suffix("__")?;
    match rest.split_once('_') {
        Some((shard, range)) => Some((shard.parse().ok()?, Some(range.parse().ok()?))),
        None => Some((rest.parse().ok()?, None)),
    }
}

fn lower_auto_random(options: &[sqlparser::ast::ColumnOptionDef]) -> Option<u32> {
    options.iter().find_map(|opt| match &opt.option {
        sqlparser::ast::ColumnOption::Comment(comment) => {
            parse_auto_random_marker(comment).map(|(shard, _)| shard)
        }
        _ => None,
    })
}

/// `AUTO_RANDOM(shard_bits, range_bits)` range bits, when the clause spelled
/// them (`None` otherwise, including for a non-auto-random column).
fn lower_auto_random_range(options: &[sqlparser::ast::ColumnOptionDef]) -> Option<u32> {
    options.iter().find_map(|opt| match &opt.option {
        sqlparser::ast::ColumnOption::Comment(comment) => {
            parse_auto_random_marker(comment).and_then(|(_, range)| range)
        }
        _ => None,
    })
}

/// `AUTO_RANDOM(shard_bits, range_bits)` range bits of an `ALTER TABLE
/// … CHANGE/MODIFY COLUMN` option list.
fn lower_column_option_auto_random_range(options: &[sqlparser::ast::ColumnOption]) -> Option<u32> {
    options.iter().find_map(|opt| match opt {
        sqlparser::ast::ColumnOption::Comment(comment) => {
            parse_auto_random_marker(comment).and_then(|(_, range)| range)
        }
        _ => None,
    })
}

/// `AUTO_RANDOM[(shard_bits)]` shard bits of an `ALTER TABLE … CHANGE/MODIFY
/// COLUMN` option list.
fn lower_column_option_auto_random(options: &[sqlparser::ast::ColumnOption]) -> Option<u32> {
    options.iter().find_map(|opt| match opt {
        sqlparser::ast::ColumnOption::Comment(comment) => {
            parse_auto_random_marker(comment).map(|(shard, _)| shard)
        }
        _ => None,
    })
}

/// sqlparser drops TiDB `PRIMARY KEY (...) NONCLUSTERED` / `CLUSTERED`. Mark
/// the first PK column so `lower_primary_key` can record the option; the
/// keyword itself is consumed here.
fn rewrite_primary_key_nonclustered(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 16);
    let mut i = 0;
    while i < bytes.len() {
        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            let q = bytes[i];
            out.push(q as char);
            i += 1;
            while i < bytes.len() {
                if sql.as_bytes()[i] == q {
                    out.push(q as char);
                    i += 1;
                    break;
                }
                i = push_sql_char(&mut out, sql, i);
            }
            continue;
        }
        if keyword_at(bytes, i, "PRIMARY") {
            let after_pk = skip_ws(bytes, i + "PRIMARY".len());
            if keyword_at(bytes, after_pk, "KEY") {
                let after_key = skip_ws(bytes, after_pk + "KEY".len());
                // Column-level `a int PRIMARY KEY CLUSTERED`: no column list, so
                // the marker rides on a column COMMENT option recovered in
                // `lower_create_table`.
                if let Some(marker) = if keyword_at(bytes, after_key, "NONCLUSTERED") {
                    Some((NONCLUSTERED_MARKER, "NONCLUSTERED".len()))
                } else if keyword_at(bytes, after_key, "CLUSTERED") {
                    Some((CLUSTERED_MARKER, "CLUSTERED".len()))
                } else {
                    None
                } {
                    out.push_str(&sql[i..after_key]);
                    out.push_str("COMMENT '");
                    out.push_str(marker.0);
                    out.push('\'');
                    i = skip_ws(bytes, after_key + marker.1);
                    continue;
                }
                // TiDB allows an index name between `KEY` and the column list
                // (`PRIMARY KEY idx_0 (a, b) NONCLUSTERED`).
                let after_key = if after_key < bytes.len() && bytes[after_key] != b'(' {
                    skip_index_name(bytes, after_key)
                } else {
                    after_key
                };
                if after_key < bytes.len()
                    && bytes[after_key] == b'('
                    && let Some(close) = matching_paren(bytes, after_key)
                {
                    let after_close = skip_ws(bytes, close + 1);
                    let marker = if keyword_at(bytes, after_close, "NONCLUSTERED") {
                        Some(NONCLUSTERED_MARKER)
                    } else if keyword_at(bytes, after_close, "CLUSTERED") {
                        Some(CLUSTERED_MARKER)
                    } else {
                        None
                    };
                    if let Some(marker) = marker {
                        out.push_str(&sql[i..after_key + 1]);
                        let mut j = skip_ws(bytes, after_key + 1);
                        if j < bytes.len() && bytes[j] == b'`' {
                            out.push('`');
                            j += 1;
                        }
                        out.push_str(marker);
                        i = j;
                        continue;
                    }
                }
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

fn escape_backticks(name: &str) -> String {
    name.replace('`', "``")
}

const ALTER_INDEX_MARKER: &str = "__sealdb_alter_index__";
const ALTER_CHECK_MARKER: &str = "__sealdb_alter_check__";

/// MySQL `ALTER TABLE t DROP KEY name` is a synonym of `DROP INDEX name`;
/// sqlparser only knows the latter.
fn rewrite_alter_drop_key(sql: &str) -> String {
    let bytes = sql.as_bytes();
    if !keyword_at(bytes, skip_ws(bytes, 0), "ALTER") {
        return sql.to_string();
    }
    let mut out = String::with_capacity(sql.len() + 2);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "DROP") {
            let after_drop = skip_ws(bytes, i + "DROP".len());
            if after_drop > i + "DROP".len() && keyword_at(bytes, after_drop, "KEY") {
                out.push_str("DROP INDEX");
                i = after_drop + "KEY".len();
                continue;
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

/// sqlparser has no `ALTER TABLE t ALTER CONSTRAINT name [NOT] ENFORCED`.
/// Rewrite to a marked `RENAME COLUMN` that `lower_alter_spec` turns back into
/// AlterCheck.
fn rewrite_alter_constraint(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 24);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "ALTER") {
            let after_alter = skip_ws(bytes, i + "ALTER".len());
            if keyword_at(bytes, after_alter, "CONSTRAINT") {
                let after_constraint = skip_ws(bytes, after_alter + "CONSTRAINT".len());
                let (name, after_name) = read_ident(bytes, after_constraint);
                let after_name = skip_ws(bytes, after_name);
                let (enforced, after_mode) = if keyword_at(bytes, after_name, "NOT") {
                    let after_not = skip_ws(bytes, after_name + "NOT".len());
                    if keyword_at(bytes, after_not, "ENFORCED") {
                        (Some("NOT ENFORCED"), after_not + "ENFORCED".len())
                    } else {
                        (None, after_name)
                    }
                } else if keyword_at(bytes, after_name, "ENFORCED") {
                    (Some("ENFORCED"), after_name + "ENFORCED".len())
                } else {
                    (None, after_name)
                };
                if !name.is_empty()
                    && let Some(mode) = enforced
                {
                    out.push_str("RENAME COLUMN `");
                    out.push_str(ALTER_CHECK_MARKER);
                    out.push_str(&escape_backticks(&name));
                    out.push_str("` TO `");
                    out.push_str(mode);
                    out.push('`');
                    i = after_mode;
                    continue;
                }
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

/// sqlparser has no `ALTER TABLE t ALTER INDEX name [IN]VISIBLE`. Rewrite to a
/// marked `RENAME COLUMN` that `lower_alter_spec` turns back into
/// AlterIndexVisibility.
fn rewrite_alter_index_visibility(sql: &str) -> Result<String> {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 24);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "ALTER") {
            let after_alter = skip_ws(bytes, i + "ALTER".len());
            if keyword_at(bytes, after_alter, "INDEX") {
                let after_index = skip_ws(bytes, after_alter + "INDEX".len());
                let quoted = bytes.get(after_index) == Some(&b'`');
                let (name, after_name) = read_ident(bytes, after_index);
                let after_name = skip_ws(bytes, after_name);
                let (visibility, after_vis) = if keyword_at(bytes, after_name, "INVISIBLE") {
                    ("INVISIBLE", after_name + "INVISIBLE".len())
                } else if keyword_at(bytes, after_name, "VISIBLE") {
                    ("VISIBLE", after_name + "VISIBLE".len())
                } else {
                    ("", after_name)
                };
                if !name.is_empty() && !visibility.is_empty() {
                    // `ALTER INDEX` takes an identifier; `PRIMARY` is reserved,
                    // so TiDB reports a syntax error at that token.
                    if !quoted && name.eq_ignore_ascii_case("PRIMARY") {
                        let near = sql[after_index..].trim_end();
                        let near = near.trim_end_matches(';').trim_end();
                        // TiDB (MySQL) reports the 1-based column of the
                        // token's last byte.
                        let col = after_index + name.len();
                        return Err(Error::new(
                            ERR_PARSE_ERROR,
                            format!(
                                "You have an error in your SQL syntax; check the manual that corresponds to your TiDB version for the right syntax to use line 1 column {col} near \"{near};\" "
                            ),
                        ));
                    }
                    out.push_str("RENAME COLUMN `");
                    out.push_str(ALTER_INDEX_MARKER);
                    out.push_str(&escape_backticks(&name));
                    out.push_str("` TO `");
                    out.push_str(visibility);
                    out.push('`');
                    i = after_vis;
                    continue;
                }
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    Ok(out)
}

/// sqlparser has no `DROP GLOBAL TEMPORARY TABLE`. Rewrite it to
/// `DROP TEMPORARY TABLE` and record, per temporary DROP statement, whether the
/// original named GLOBAL (the `DropTableStmt` lowering consumes the flags).
fn rewrite_drop_global_temporary(sql: &str, ctx: &ParseContext) -> String {
    ctx.pending_drop_global_temp.borrow_mut().clear();
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "DROP") && at_statement_start(bytes, i) {
            let after_drop = skip_ws(bytes, i + "DROP".len());
            let (global, after_global) = if keyword_at(bytes, after_drop, "GLOBAL") {
                (true, skip_ws(bytes, after_drop + "GLOBAL".len()))
            } else {
                (false, after_drop)
            };
            let (after_temp, is_temp) = if keyword_at(bytes, after_global, "TEMPORARY") {
                (skip_ws(bytes, after_global + "TEMPORARY".len()), true)
            } else if keyword_at(bytes, after_global, "TEMP") {
                (skip_ws(bytes, after_global + "TEMP".len()), true)
            } else {
                (after_global, false)
            };
            if is_temp && keyword_at(bytes, after_temp, "TABLE") {
                ctx.pending_drop_global_temp.borrow_mut().push(global);
                // Both spellings lowered to `DROP TEMPORARY TABLE`; sqlparser
                // accepts TABLES too, but the lowering reads `temporary`.
                out.push_str("DROP TEMPORARY TABLE");
                i = after_temp + "TABLE".len();
                continue;
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

/// Take the GLOBAL flag recorded for the next temporary DROP statement.
fn take_drop_global_temp_flag(ctx: &ParseContext) -> bool {
    let mut flags = ctx.pending_drop_global_temp.borrow_mut();
    if flags.is_empty() {
        false
    } else {
        flags.remove(0)
    }
}

fn split_rename_index_marker(encoded: &str) -> Result<(String, String)> {
    let (old_name, new_name) = encoded
        .split_once(RENAME_INDEX_SEP)
        .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "malformed RENAME INDEX marker"))?;
    Ok((old_name.to_string(), new_name.to_string()))
}

fn rewrite_admin_show_ddl(sql: &str, ctx: &ParseContext) -> Result<String> {
    ctx.pending_admin_op.borrow_mut().take();
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 24);
    let mut i = 0;
    'stmt: while i < bytes.len() {
        if keyword_at(bytes, i, "ADMIN") && at_statement_start(bytes, i) {
            let after_admin = skip_ws(bytes, i + "ADMIN".len());
            // `ADMIN CLEANUP TABLE LOCK <tables>` needs its table list, which
            // the misc allowlist extractor lowers; leave it for that pass
            // instead of the SUPER-only `DO 0` fallback below.
            if keyword_at(bytes, after_admin, "CLEANUP") {
                let ch = sql[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                continue;
            }
            // `ADMIN SET|UNSET BDR ROLE <role>`: record the operation and emit
            // `DO 0`; the session checks SUPER and applies it.
            let mut bdr = None;
            if keyword_at(bytes, after_admin, "SET") {
                let after_op = skip_ws(bytes, after_admin + "SET".len());
                if keyword_at(bytes, after_op, "BDR") {
                    let after_bdr = skip_ws(bytes, after_op + "BDR".len());
                    if keyword_at(bytes, after_bdr, "ROLE") {
                        let role_start = skip_ws(bytes, after_bdr + "ROLE".len());
                        if let Ok((role, end)) = parse_quoted_or_ident(bytes, role_start) {
                            if !role.eq_ignore_ascii_case("primary")
                                && !role.eq_ignore_ascii_case("secondary")
                            {
                                return Err(tidb_syntax_error_at(sql, role_start));
                            }
                            bdr = Some((AdminOp::SetBdr(role), end));
                        }
                    }
                }
            } else if keyword_at(bytes, after_admin, "UNSET") {
                let after_op = skip_ws(bytes, after_admin + "UNSET".len());
                if keyword_at(bytes, after_op, "BDR") {
                    let after_bdr = skip_ws(bytes, after_op + "BDR".len());
                    if keyword_at(bytes, after_bdr, "ROLE") {
                        bdr = Some((AdminOp::UnsetBdr, after_bdr + "ROLE".len()));
                    }
                }
            }
            if let Some((op, mut j)) = bdr {
                while j < bytes.len() && bytes[j] != b';' {
                    j += 1;
                }
                *ctx.pending_admin_op.borrow_mut() = Some(op);
                out.push_str("DO 0");
                i = j;
                continue;
            }
            // `ADMIN FLUSH SESSION|GLOBAL PLAN_CACHE`: record the scope and
            // emit `DO 0`; the session flushes (or errors for GLOBAL).
            if keyword_at(bytes, after_admin, "FLUSH") {
                let after_flush = skip_ws(bytes, after_admin + "FLUSH".len());
                let (op, mut j) = if keyword_at(bytes, after_flush, "SESSION") {
                    (
                        Some(AdminOp::FlushSessionPlanCache),
                        after_flush + "SESSION".len(),
                    )
                } else if keyword_at(bytes, after_flush, "GLOBAL") {
                    (
                        Some(AdminOp::FlushGlobalPlanCache),
                        after_flush + "GLOBAL".len(),
                    )
                } else {
                    (None, after_flush)
                };
                if let Some(op) = op {
                    while j < bytes.len() && bytes[j] != b';' {
                        j += 1;
                    }
                    *ctx.pending_admin_op.borrow_mut() = Some(op);
                    out.push_str("DO 0");
                    i = j;
                    continue;
                }
            }
            if keyword_at(bytes, after_admin, "CHECK") {
                let after_check = skip_ws(bytes, after_admin + "CHECK".len());
                // `ADMIN CHECK TABLE t[, …]`
                if keyword_at(bytes, after_check, "TABLE")
                    && let Ok((tables, after_tables)) =
                        parse_table_name_list(bytes, skip_ws(bytes, after_check + "TABLE".len()))
                {
                    *ctx.pending_admin_op.borrow_mut() = Some(AdminOp::CheckTable { tables });
                    out.push_str("DO 0");
                    let mut j = after_tables;
                    while j < bytes.len() && bytes[j] != b';' {
                        j += 1;
                    }
                    i = j;
                    continue 'stmt;
                }
                // `ADMIN CHECK INDEX t idx [(lo, hi), …]`
                if keyword_at(bytes, after_check, "INDEX")
                    && let Ok((table, after_table)) =
                        parse_table_name(bytes, skip_ws(bytes, after_check + "INDEX".len()))
                    && let Ok((index, after_index)) =
                        parse_quoted_or_ident(bytes, skip_ws(bytes, after_table))
                    && !index.is_empty()
                {
                    let (ranges, after_ranges) = parse_handle_ranges(bytes, after_index);
                    *ctx.pending_admin_op.borrow_mut() = Some(AdminOp::CheckIndex {
                        table,
                        index,
                        ranges,
                    });
                    out.push_str("DO 0");
                    let mut j = after_ranges;
                    while j < bytes.len() && bytes[j] != b';' {
                        j += 1;
                    }
                    i = j;
                    continue 'stmt;
                }
            }
            if keyword_at(bytes, after_admin, "CHECKSUM") {
                let after_checksum = skip_ws(bytes, after_admin + "CHECKSUM".len());
                if keyword_at(bytes, after_checksum, "TABLE")
                    && let Ok((tables, after_tables)) =
                        parse_table_name_list(bytes, skip_ws(bytes, after_checksum + "TABLE".len()))
                {
                    *ctx.pending_admin_op.borrow_mut() = Some(AdminOp::ChecksumTable { tables });
                    out.push_str("DO 0");
                    let mut j = after_tables;
                    while j < bytes.len() && bytes[j] != b';' {
                        j += 1;
                    }
                    i = j;
                    continue 'stmt;
                }
            }
            if keyword_at(bytes, after_admin, "RECOVER") {
                // `ADMIN RECOVER INDEX <table> <index>`: record the target so
                // the session can re-add missing index entries.
                let after_recover = skip_ws(bytes, after_admin + "RECOVER".len());
                if keyword_at(bytes, after_recover, "INDEX")
                    && let Ok((table, after_table)) =
                        parse_table_name(bytes, after_recover + "INDEX".len())
                    && let Ok((index, after_index)) =
                        parse_quoted_or_ident(bytes, skip_ws(bytes, after_table))
                    && !index.is_empty()
                {
                    let mut j = after_index;
                    while j < bytes.len() && bytes[j] != b';' {
                        j += 1;
                    }
                    *ctx.pending_admin_op.borrow_mut() =
                        Some(AdminOp::RecoverIndex { table, index });
                    out.push_str("DO 0");
                    i = j;
                    continue;
                }
            }
            if keyword_at(bytes, after_admin, "RELOAD") {
                // `ADMIN RELOAD [OPT_RULE_BLACKLIST|EXPR_PUSHDOWN_BLACKLIST|BINDINGS]`:
                // the blacklist tables are read into the Domain cache when the
                // statement names one, so record the target and emit `DO 0`.
                let mut j = after_admin + "RELOAD".len();
                let mut kind = AdminReloadKind::Other;
                let after_reload = skip_ws(bytes, j);
                if keyword_at(bytes, after_reload, "STATS_EXTENDED") {
                    let mut j = after_reload + "STATS_EXTENDED".len();
                    while j < bytes.len() && bytes[j] != b';' {
                        j += 1;
                    }
                    *ctx.pending_admin_op.borrow_mut() = Some(AdminOp::ReloadStatsExtended);
                    out.push_str("DO 0");
                    i = j;
                    continue;
                }
                for (keyword, target) in [
                    ("OPT_RULE_BLACKLIST", AdminReloadKind::OptRuleBlacklist),
                    (
                        "EXPR_PUSHDOWN_BLACKLIST",
                        AdminReloadKind::ExprPushdownBlacklist,
                    ),
                ] {
                    if keyword_at(bytes, after_reload, keyword) {
                        kind = target;
                        j = after_reload + keyword.len();
                        break;
                    }
                }
                while j < bytes.len() && bytes[j] != b';' {
                    j += 1;
                }
                ctx.pending_admin_reload.set(Some(kind));
                *ctx.pending_admin_op.borrow_mut() = Some(AdminOp::Other);
                out.push_str("DO 0");
                i = j;
                continue;
            }
            if keyword_at(bytes, after_admin, "SHOW") {
                let after_show = skip_ws(bytes, after_admin + "SHOW".len());
                if keyword_at(bytes, after_show, "BDR") {
                    let after_bdr = skip_ws(bytes, after_show + "BDR".len());
                    if keyword_at(bytes, after_bdr, "ROLE") {
                        let mut j = after_bdr + "ROLE".len();
                        while j < bytes.len() && bytes[j] != b';' {
                            j += 1;
                        }
                        *ctx.pending_admin_op.borrow_mut() = Some(AdminOp::ShowBdr);
                        out.push_str("DO 0");
                        i = j;
                        continue;
                    }
                }
                if keyword_at(bytes, after_show, "DDL") {
                    let after_ddl = skip_ws(bytes, after_show + "DDL".len());
                    if keyword_at(bytes, after_ddl, "JOBS") {
                        let after_jobs = after_ddl + "JOBS".len();
                        let next = skip_ws(bytes, after_jobs);
                        let mut num_end = next;
                        if next > after_jobs {
                            while num_end < bytes.len() && bytes[num_end].is_ascii_digit() {
                                num_end += 1;
                            }
                        }
                        out.push_str("SHOW TABLES FROM `");
                        out.push_str(SHOW_DDL_JOBS_SCHEMA);
                        out.push('`');
                        let mut end;
                        if num_end > next {
                            out.push_str(" LIKE '");
                            out.push_str(&sql[next..num_end]);
                            out.push('\'');
                            end = num_end;
                        } else {
                            end = after_jobs;
                        }
                        while end < bytes.len() && bytes[end] != b';' {
                            end += 1;
                        }
                        i = end;
                        continue;
                    }
                }
            }
            // Any other `ADMIN` command: only SUPER-gating is modeled today.
            let mut j = after_admin;
            while j < bytes.len() && bytes[j] != b';' {
                j += 1;
            }
            *ctx.pending_admin_op.borrow_mut() = Some(AdminOp::Other);
            out.push_str("DO 0");
            i = j;
            continue;
        }
        i = push_sql_char(&mut out, sql, i);
    }
    Ok(out)
}

fn decode_show_ddl_jobs(show: &mut ShowStmt) {
    if show.kind == ShowStmtKind::Tables
        && show
            .db_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(SHOW_DDL_JOBS_SCHEMA))
    {
        show.kind = ShowStmtKind::DdlJobs;
        show.db_name = None;
        // The rewritten `LIKE '<n>'` carries ADMIN SHOW DDL JOBS' row limit.
        if let Some(limit) = show.pattern.take() {
            show.column = Some(limit);
        }
    }
}

fn rewrite_show_engines(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "SHOW") {
            let after_show = skip_ws(bytes, i + "SHOW".len());
            if keyword_at(bytes, after_show, "ENGINES") {
                out.push_str("SHOW TABLES FROM `");
                out.push_str(SHOW_ENGINES_SCHEMA);
                out.push('`');
                i = after_show + "ENGINES".len();
                continue;
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

fn decode_show_engines(show: &mut ShowStmt) {
    if show.kind == ShowStmtKind::Tables
        && show
            .db_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(SHOW_ENGINES_SCHEMA))
    {
        show.kind = ShowStmtKind::Engines;
        show.db_name = None;
    }
}

fn rewrite_show_master_status(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "SHOW") {
            let after_show = skip_ws(bytes, i + "SHOW".len());
            if keyword_at(bytes, after_show, "MASTER") {
                let after_master = skip_ws(bytes, after_show + "MASTER".len());
                if keyword_at(bytes, after_master, "STATUS") {
                    out.push_str("SHOW TABLES FROM `");
                    out.push_str(SHOW_MASTER_STATUS_SCHEMA);
                    out.push('`');
                    i = after_master + "STATUS".len();
                    continue;
                }
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

fn decode_show_master_status(show: &mut ShowStmt) {
    if show.kind == ShowStmtKind::Tables
        && show
            .db_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(SHOW_MASTER_STATUS_SCHEMA))
    {
        show.kind = ShowStmtKind::MasterStatus;
        show.db_name = None;
    }
}

fn rewrite_show_privileges(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "SHOW") {
            let after_show = skip_ws(bytes, i + "SHOW".len());
            if keyword_at(bytes, after_show, "PRIVILEGES") {
                out.push_str("SHOW TABLES FROM `");
                out.push_str(SHOW_PRIVILEGES_SCHEMA);
                out.push('`');
                i = after_show + "PRIVILEGES".len();
                continue;
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

fn decode_show_privileges(show: &mut ShowStmt) {
    if show.kind == ShowStmtKind::Tables
        && show
            .db_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(SHOW_PRIVILEGES_SCHEMA))
    {
        show.kind = ShowStmtKind::Privileges;
        show.db_name = None;
    }
}

/// `TABLE t` / `EXPLAIN TABLE t` / `DESC[RIBE] TABLE t`: MySQL synonyms for a
/// `SELECT * FROM t` (the EXPLAIN forms explain that select).
fn rewrite_table_statements(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 16);
    let mut i = 0;
    let mut at_stmt_start = true;
    while i < bytes.len() {
        if at_stmt_start {
            let j = skip_ws(bytes, i);
            if keyword_at(bytes, j, "EXPLAIN") || keyword_at(bytes, j, "DESCRIBE") {
                let kw_len = if keyword_at(bytes, j, "EXPLAIN") {
                    7
                } else {
                    8
                };
                let after_kw = skip_ws(bytes, j + kw_len);
                if keyword_at(bytes, after_kw, "TABLE") {
                    out.push_str("EXPLAIN SELECT * FROM ");
                    i = skip_ws(bytes, after_kw + "TABLE".len());
                    at_stmt_start = false;
                    continue;
                }
            } else if keyword_at(bytes, j, "DESC") {
                let after_kw = skip_ws(bytes, j + 4);
                if keyword_at(bytes, after_kw, "TABLE") {
                    out.push_str("EXPLAIN SELECT * FROM ");
                    i = skip_ws(bytes, after_kw + "TABLE".len());
                    at_stmt_start = false;
                    continue;
                }
            }
            if keyword_at(bytes, j, "TABLE") {
                out.push_str("SELECT * FROM ");
                i = skip_ws(bytes, j + "TABLE".len());
                at_stmt_start = false;
                continue;
            }
        }
        if bytes[i] == b';' {
            at_stmt_start = true;
        } else if !bytes[i].is_ascii_whitespace() {
            at_stmt_start = false;
        }
        // A `TABLE t` query expression can also appear inside a CTE body,
        // a parenthesized query (`FROM (TABLE t) x`), a set operation, or
        // after another query expression (`INSERT INTO … WITH c AS (TABLE t)
        // TABLE c FOR UPDATE OF c`). Rewrite it to `SELECT * FROM t` as
        // well; leave DDL (`CREATE/ALTER/DROP TABLE …`) alone since those
        // are not preceded by query-expression punctuation/keywords.
        if !at_stmt_start && keyword_at(bytes, i, "TABLE") {
            let prev = out.trim_end().as_bytes().last().copied();
            let prev_is_open = matches!(prev, Some(b'(' | b')' | b','));
            let prev_word = out
                .trim_end()
                .rsplit(|c: char| !c.is_ascii_alphabetic() && c != '_')
                .next()
                .unwrap_or("");
            let stmt_bytes = out
                .rfind(';')
                .map(|p| out[p + 1..].trim_start())
                .unwrap_or_else(|| out.trim_start())
                .as_bytes();
            let in_alter_stmt = keyword_at(stmt_bytes, 0, "ALTER");
            let prev_is_query_kw = ["AS", "UNION", "ALL"]
                .iter()
                .any(|kw| prev_word.eq_ignore_ascii_case(kw))
                || (prev_word.eq_ignore_ascii_case("WITH") && !in_alter_stmt);
            let after = skip_ws(bytes, i + "TABLE".len());
            let next_ok = after < bytes.len()
                && (bytes[after].is_ascii_alphanumeric()
                    || bytes[after] == b'_'
                    || bytes[after] == b'`');
            if (prev_is_open || prev_is_query_kw) && next_ok {
                out.push_str("SELECT * FROM ");
                i = after;
                at_stmt_start = false;
                continue;
            }
        }
        let ch = sql[i..].chars().next().expect("sql index in bounds");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// sqlparser has no `SHOW BINDINGS`; rewrite to SHOW TABLES FROM a marker schema.
fn rewrite_show_bindings(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 24);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "SHOW") {
            let after_show = skip_ws(bytes, i + "SHOW".len());
            if keyword_at(bytes, after_show, "BINDINGS") {
                out.push_str("SHOW TABLES FROM `");
                out.push_str(SHOW_BINDINGS_SCHEMA);
                out.push('`');
                i = after_show + "BINDINGS".len();
                continue;
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

fn decode_show_bindings(show: &mut ShowStmt) {
    if show.kind == ShowStmtKind::Tables
        && show
            .db_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(SHOW_BINDINGS_SCHEMA))
    {
        show.kind = ShowStmtKind::Bindings;
        show.db_name = None;
    }
}

/// sqlparser has no `SHOW WARNINGS`; rewrite to SHOW TABLES FROM a marker schema.
/// `DROP TABLES …` — MySQL/TiDB accept the plural object keyword.
fn rewrite_drop_tables(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "DROP") {
            let after = skip_ws_and_comments(bytes, i + 4);
            if keyword_at(bytes, after, "TABLES") {
                out.push_str(&sql[i..after]);
                out.push_str("TABLE");
                i = after + 6;
                continue;
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

/// Marker put in front of a column name expanded from
/// `ADD COLUMN IF NOT EXISTS …`: sqlparser's MySQL dialect drops the clause, so
/// the rewrite carries it to `lower_alter_spec` through the name.
const ADD_COLUMN_IF_NOT_EXISTS_MARKER: &str = "__sealdb_add_if_not_exists__";

/// MySQL `ALTER TABLE t ADD COLUMN (c1 def, c2 def)` (TiDB accepts a
/// parenthesized column list). sqlparser only knows the single-column form, so
/// expand it into one `ADD COLUMN` per definition.
fn rewrite_alter_add_columns_paren(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 16);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "ADD") {
            let after_add = skip_ws(bytes, i + "ADD".len());
            if keyword_at(bytes, after_add, "COLUMN") {
                let mut open = skip_ws(bytes, after_add + "COLUMN".len());
                // `ADD COLUMN IF NOT EXISTS (…)` keeps the clause on every
                // expanded definition.
                let mut if_not_exists = false;
                if keyword_at(bytes, open, "IF") {
                    let not = skip_ws(bytes, open + "IF".len());
                    if keyword_at(bytes, not, "NOT") {
                        let exists = skip_ws(bytes, not + "NOT".len());
                        if keyword_at(bytes, exists, "EXISTS") {
                            if_not_exists = true;
                            open = skip_ws(bytes, exists + "EXISTS".len());
                        }
                    }
                }
                if open < bytes.len()
                    && bytes[open] == b'('
                    && let Some(close) = matching_paren(bytes, open)
                {
                    let parts = split_top_level_commas(&sql[open + 1..close]);
                    for (pos, part) in parts.iter().enumerate() {
                        if pos > 0 {
                            out.push_str(", ");
                        }
                        let trimmed = part.trim();
                        // TiDB's parenthesized list mixes column and index
                        // definitions; only column definitions get `ADD COLUMN`.
                        let bytes = trimmed.as_bytes();
                        let index_def = [
                            "INDEX",
                            "KEY",
                            "UNIQUE",
                            "PRIMARY",
                            "FULLTEXT",
                            "SPATIAL",
                            "CONSTRAINT",
                            "FOREIGN",
                            "CHECK",
                        ]
                        .iter()
                        .any(|keyword| keyword_at(bytes, 0, keyword));
                        out.push_str(if index_def { "ADD " } else { "ADD COLUMN " });
                        if if_not_exists && !index_def {
                            out.push_str(ADD_COLUMN_IF_NOT_EXISTS_MARKER);
                        }
                        out.push_str(trimmed);
                    }
                    i = close + 1;
                    continue;
                }
                if if_not_exists {
                    out.push_str("ADD COLUMN ");
                    out.push_str(ADD_COLUMN_IF_NOT_EXISTS_MARKER);
                    i = open;
                    continue;
                }
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

/// Split on commas that are not nested in parens or quotes.
fn split_top_level_commas(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' | b'`' => {
                let quote = bytes[i];
                let start = i;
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
                current.push_str(&text[start..i]);
                continue;
            }
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                parts.push(std::mem::take(&mut current));
                i += 1;
                continue;
            }
            _ => {}
        }
        let ch = text[i..].chars().next().unwrap();
        current.push(ch);
        i += ch.len_utf8();
    }
    parts.push(current);
    parts
}

fn rewrite_show_warnings(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 24);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "SHOW") {
            let after_show = skip_ws(bytes, i + "SHOW".len());
            if keyword_at(bytes, after_show, "WARNINGS") {
                out.push_str("SHOW TABLES FROM `");
                out.push_str(SHOW_WARNINGS_SCHEMA);
                out.push('`');
                i = after_show + "WARNINGS".len();
                continue;
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

/// sqlparser has no `SHOW STATS_TOPN`; rewrite to SHOW TABLES FROM a marker
/// schema while keeping the `WHERE` clause, then decode it back.
fn rewrite_show_stats_topn(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 24);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "SHOW") {
            let after_show = skip_ws(bytes, i + "SHOW".len());
            if keyword_at(bytes, after_show, "STATS_TOPN") {
                out.push_str("SHOW TABLES FROM `");
                out.push_str(SHOW_STATS_TOPN_SCHEMA);
                out.push('`');
                i = after_show + "STATS_TOPN".len();
                continue;
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

/// TiDB `SHOW STATS_BUCKETS [WHERE …]`; sqlparser has no such statement, so
/// it is rewritten to `SHOW TABLES FROM <marker>` (keeping the `WHERE`), and
/// decoded back to `StatsBuckets`.
fn rewrite_show_stats_buckets(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "SHOW") {
            let after_show = skip_ws(bytes, i + "SHOW".len());
            if keyword_at(bytes, after_show, "STATS_BUCKETS") {
                out.push_str("SHOW TABLES FROM `");
                out.push_str(SHOW_STATS_BUCKETS_SCHEMA);
                out.push('`');
                i = after_show + "STATS_BUCKETS".len();
                continue;
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

fn decode_show_stats_buckets(show: &mut ShowStmt) {
    if show.kind == ShowStmtKind::Tables
        && show
            .db_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(SHOW_STATS_BUCKETS_SCHEMA))
    {
        show.kind = ShowStmtKind::StatsBuckets;
        show.db_name = None;
    }
}

/// TiDB `SHOW STATS_HISTOGRAMS [WHERE …]`; sqlparser has no such statement, so
/// it is rewritten to `SHOW TABLES FROM <marker>` (keeping the `WHERE`), and
/// decoded back to `StatsHistograms`.
fn rewrite_show_stats_histograms(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "SHOW") {
            let after_show = skip_ws(bytes, i + "SHOW".len());
            if keyword_at(bytes, after_show, "STATS_HISTOGRAMS") {
                out.push_str("SHOW TABLES FROM `");
                out.push_str(SHOW_STATS_HISTOGRAMS_SCHEMA);
                out.push('`');
                i = after_show + "STATS_HISTOGRAMS".len();
                continue;
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

fn decode_show_stats_histograms(show: &mut ShowStmt) {
    if show.kind == ShowStmtKind::Tables
        && show
            .db_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(SHOW_STATS_HISTOGRAMS_SCHEMA))
    {
        show.kind = ShowStmtKind::StatsHistograms;
        show.db_name = None;
    }
}

/// sqlparser has no `SHOW OPEN TABLES [FROM|IN db]`; rewrite to
/// `SHOW TABLES FROM <marker>` and remember the optional database.
fn rewrite_show_open_tables(sql: &str, ctx: &ParseContext) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "SHOW") {
            let after_show = skip_ws(bytes, i + "SHOW".len());
            if keyword_at(bytes, after_show, "OPEN") {
                let after_open = skip_ws(bytes, after_show + "OPEN".len());
                if keyword_at(bytes, after_open, "TABLES") {
                    let mut end = after_open + "TABLES".len();
                    let after = skip_ws(bytes, end);
                    let mut db = None;
                    let after_kw = if keyword_at(bytes, after, "FROM") {
                        Some(after + "FROM".len())
                    } else if keyword_at(bytes, after, "IN") {
                        Some(after + "IN".len())
                    } else {
                        None
                    };
                    if let Some(after_kw) = after_kw {
                        let (name, after_name) =
                            read_quoted_or_ident(bytes, skip_ws(bytes, after_kw));
                        if !name.is_empty() {
                            db = Some(name);
                            end = after_name;
                        }
                    }
                    *ctx.pending_show_open_tables.borrow_mut() = Some(db);
                    out.push_str("SHOW TABLES FROM `");
                    out.push_str(SHOW_OPEN_TABLES_SCHEMA);
                    out.push('`');
                    i = end;
                    continue;
                }
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn decode_show_open_tables(show: &mut ShowStmt, ctx: &ParseContext) {
    if show.kind == ShowStmtKind::Tables
        && show
            .db_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(SHOW_OPEN_TABLES_SCHEMA))
    {
        show.kind = ShowStmtKind::OpenTables;
        show.db_name = ctx.pending_show_open_tables.borrow_mut().take().flatten();
    }
}

fn rewrite_show_errors(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 24);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "SHOW") {
            let after_show = skip_ws(bytes, i + "SHOW".len());
            if keyword_at(bytes, after_show, "ERRORS") {
                out.push_str("SHOW TABLES FROM `");
                out.push_str(SHOW_ERRORS_SCHEMA);
                out.push('`');
                i = after_show + "ERRORS".len();
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn decode_show_errors(show: &mut ShowStmt) {
    if show.kind == ShowStmtKind::Tables
        && show
            .db_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(SHOW_ERRORS_SCHEMA))
    {
        show.kind = ShowStmtKind::Errors;
        show.db_name = None;
    }
}

fn rewrite_show_builtins(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 24);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "SHOW") {
            let after_show = skip_ws(bytes, i + "SHOW".len());
            if keyword_at(bytes, after_show, "BUILTINS") {
                out.push_str("SHOW TABLES FROM `");
                out.push_str(SHOW_BUILTINS_SCHEMA);
                out.push('`');
                i = after_show + "BUILTINS".len();
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn decode_show_builtins(show: &mut ShowStmt) {
    if show.kind == ShowStmtKind::Tables
        && show
            .db_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(SHOW_BUILTINS_SCHEMA))
    {
        show.kind = ShowStmtKind::Builtins;
        show.db_name = None;
    }
}

fn rewrite_show_table_status(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "SHOW") {
            let after_show = skip_ws(bytes, i + "SHOW".len());
            if keyword_at(bytes, after_show, "TABLE") {
                let after_table = skip_ws(bytes, after_show + "TABLE".len());
                if keyword_at(bytes, after_table, "STATUS") {
                    out.push_str("SHOW TABLES FROM `");
                    out.push_str(SHOW_TABLE_STATUS_SCHEMA);
                    out.push('`');
                    i = after_table + "STATUS".len();
                    continue;
                }
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn decode_show_table_status(show: &mut ShowStmt) {
    if show.kind == ShowStmtKind::Tables
        && show
            .db_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(SHOW_TABLE_STATUS_SCHEMA))
    {
        show.kind = ShowStmtKind::TableStatus;
        show.db_name = None;
    }
}

/// sqlparser has no `SHOW TABLE <tbl> NEXT_ROW_ID`; rewrite the statement to
/// `SHOW TABLES FROM <marker>` and remember the named table.
fn rewrite_show_next_row_id(sql: &str, ctx: &ParseContext) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "SHOW") {
            let after_show = skip_ws(bytes, i + "SHOW".len());
            if keyword_at(bytes, after_show, "TABLE") {
                let after_table = skip_ws(bytes, after_show + "TABLE".len());
                let (first, after_first) = read_quoted_or_ident(bytes, after_table);
                let mut table = TableName::new(None, first);
                let mut end = skip_ws(bytes, after_first);
                if !table.name.is_empty() && end < bytes.len() && bytes[end] == b'.' {
                    let (second, after_second) =
                        read_quoted_or_ident(bytes, skip_ws(bytes, end + 1));
                    if !second.is_empty() {
                        table = TableName::new(Some(table.name), second);
                        end = skip_ws(bytes, after_second);
                    }
                }
                if !table.name.is_empty() && keyword_at(bytes, end, "NEXT_ROW_ID") {
                    *ctx.pending_show_next_row_id.borrow_mut() = Some(table);
                    out.push_str("SHOW TABLES FROM `");
                    out.push_str(SHOW_NEXT_ROW_ID_SCHEMA);
                    out.push('`');
                    i = end + "NEXT_ROW_ID".len();
                    continue;
                }
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

fn decode_show_stats_topn(show: &mut ShowStmt) {
    if show.kind == ShowStmtKind::Tables
        && show
            .db_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(SHOW_STATS_TOPN_SCHEMA))
    {
        show.kind = ShowStmtKind::StatsTopN;
        show.db_name = None;
    }
}

fn decode_show_warnings(show: &mut ShowStmt) {
    if show.kind == ShowStmtKind::Tables
        && show
            .db_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(SHOW_WARNINGS_SCHEMA))
    {
        show.kind = ShowStmtKind::Warnings;
        show.db_name = None;
    }
}

fn decode_show_next_row_id(show: &mut ShowStmt, ctx: &ParseContext) {
    if show.kind == ShowStmtKind::Tables
        && show
            .db_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(SHOW_NEXT_ROW_ID_SCHEMA))
    {
        show.kind = ShowStmtKind::NextRowId;
        show.db_name = None;
        show.table = ctx.pending_show_next_row_id.borrow_mut().take();
    }
}

/// TiDB accepts a bare (or backticked) identifier after `LIKE` in
/// `SHOW COLUMNS|FIELDS|TABLES`, treats it as a column reference, and fails
/// resolving it with 1054. sqlparser requires a string literal there, so the
/// identifier is rejected before parsing with TiDB's error.
fn reject_show_like_identifier(sql: &str) -> Result<()> {
    let bytes = sql.as_bytes();
    let mut i = skip_ws_and_comments(bytes, 0);
    if !keyword_at(bytes, i, "SHOW") {
        return Ok(());
    }
    i = skip_ws_and_comments(bytes, i + "SHOW".len());
    if keyword_at(bytes, i, "FULL") {
        i = skip_ws_and_comments(bytes, i + "FULL".len());
    }
    let mut show_target = false;
    for keyword in ["COLUMNS", "FIELDS", "TABLES"] {
        if keyword_at(bytes, i, keyword) {
            i += keyword.len();
            show_target = true;
            break;
        }
    }
    if !show_target {
        return Ok(());
    }
    while i < bytes.len() {
        i = skip_ws_and_comments(bytes, i);
        let Some(&byte) = bytes.get(i) else {
            break;
        };
        if byte == b';' {
            break;
        }
        if byte == b'\'' || byte == b'"' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if keyword_at(bytes, i, "LIKE") {
            let value = skip_ws_and_comments(bytes, i + "LIKE".len());
            let unknown = |name: &str| {
                Error::new(
                    ERR_BAD_FIELD,
                    format!("Unknown column '{name}' in 'where clause'"),
                )
            };
            match bytes.get(value) {
                Some(b'\'') | Some(b'"') => return Ok(()),
                Some(b'`') => {
                    let end = skip_quoted(bytes, value);
                    let name = String::from_utf8_lossy(&bytes[value + 1..end.saturating_sub(1)])
                        .to_ascii_lowercase();
                    return Err(unknown(&name));
                }
                Some(&first) if is_ident_byte(first) => {
                    let mut end = value;
                    while end < bytes.len() && is_ident_byte(bytes[end]) {
                        end += 1;
                    }
                    let name = String::from_utf8_lossy(&bytes[value..end]).to_ascii_lowercase();
                    return Err(unknown(&name));
                }
                _ => return Ok(()),
            }
        }
        if is_ident_byte(byte) {
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    Ok(())
}

/// TiDB's `DESCRIBE tbl [col]` grammar takes only an identifier (bare or
/// backticked) after the table. A string literal (`DESCRIBE t 'I%'`) or a
/// stray character glued to the column (`DESCRIBE t I%`) is a MySQL syntax
/// error at that token; sqlparser would otherwise accept the literal as a
/// column or report its own message.
/// Reject user-authored calls into the private internal function namespace
/// (rewrite-audit AU-008).
///
/// The parser bridge lowers several MySQL constructs (`TRIM(LEADING …)`,
/// `LIKE … ESCAPE …`, `!`, …) and the session passes user-variable values
/// through synthetic functions such as `__sealdb_getvar` / `__collate`. None of
/// them exist in TiDB, so a direct call from user SQL must report 1305 exactly
/// like any other unknown function instead of reaching the internal evaluator
/// dispatch. The scan runs on the original text (before the rewrites inject
/// those names) and skips string literals and comments; executable MySQL
/// comments (`/*! … */`) are scanned because the bridge expands them.
fn reject_internal_function_calls(sql: &str) -> Result<()> {
    let bytes = sql.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' => {
                let (_, end) = quoted_content(sql, i, b'\'');
                i = end;
            }
            b'"' => {
                // ANSI_QUOTES treats `"…"` as an identifier, so a quoted
                // reserved name followed by `(` is a function call too.
                let (content, end) = quoted_content(sql, i, b'"');
                if internal::is_reserved_internal_function(&content)
                    && followed_by_open_paren(sql, end)
                {
                    return Err(unknown_internal_function(sql, i, &content));
                }
                i = end;
            }
            b'`' => {
                let (content, end) = quoted_content(sql, i, b'`');
                if internal::is_reserved_internal_function(&content)
                    && followed_by_open_paren(sql, end)
                {
                    return Err(unknown_internal_function(sql, i, &content));
                }
                i = end;
            }
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'-' if i + 1 < bytes.len()
                && bytes[i + 1] == b'-'
                && (i + 2 >= bytes.len() || bytes[i + 2].is_ascii_whitespace()) =>
            {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                if i + 2 < bytes.len() && bytes[i + 2] == b'!' {
                    // Executable version comment: the bridge expands the body
                    // into real SQL, so keep scanning inside it.
                    i += 3;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                } else {
                    i += 2;
                    while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                        i += 1;
                    }
                    i = (i + 2).min(bytes.len());
                }
            }
            b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' | b'_' | b'$' => {
                let start = i;
                i += 1;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'$'))
                {
                    i += 1;
                }
                let ident = &sql[start..i];
                if internal::is_reserved_internal_function(ident) && followed_by_open_paren(sql, i)
                {
                    return Err(unknown_internal_function(sql, start, ident));
                }
            }
            _ => i += 1,
        }
    }
    Ok(())
}

/// Read the content of a quoted literal/identifier starting at `start`
/// (`q` is `'`, `"` or `` ` ``), returning `(unescaped_content, index_after)`.
fn quoted_content(sql: &str, start: usize, q: u8) -> (String, usize) {
    let bytes = sql.as_bytes();
    let mut i = start + 1;
    let mut out: Vec<u8> = Vec::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && q != b'`' && i + 1 < bytes.len() {
            out.push(bytes[i + 1]);
            i += 2;
            continue;
        }
        if b == q {
            if i + 1 < bytes.len() && bytes[i + 1] == q {
                out.push(q);
                i += 2;
                continue;
            }
            return (String::from_utf8_lossy(&out).into_owned(), i + 1);
        }
        out.push(b);
        i += 1;
    }
    (String::from_utf8_lossy(&out).into_owned(), bytes.len())
}

/// Whether the next significant token after `from` is `(` (whitespace and
/// block comments are skipped).
fn followed_by_open_paren(sql: &str, mut i: usize) -> bool {
    let bytes = sql.as_bytes();
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 >= bytes.len() {
                return false;
            }
            i += 2;
            continue;
        }
        return i < bytes.len() && bytes[i] == b'(';
    }
}

/// TiDB-shaped 1305 error for a user call to an internal synthetic function.
fn unknown_internal_function(sql: &str, start: usize, ident: &str) -> Error {
    let bytes = sql.as_bytes();
    let mut dot = start;
    while dot > 0 && bytes[dot - 1].is_ascii_whitespace() {
        dot -= 1;
    }
    let mut qualified = ident.to_ascii_lowercase();
    if dot > 0 && bytes[dot - 1] == b'.' {
        let mut q = dot - 1;
        while q > 0
            && (bytes[q - 1].is_ascii_alphanumeric() || matches!(bytes[q - 1], b'_' | b'$' | b'`'))
        {
            q -= 1;
        }
        if q < dot - 1 {
            let schema = sql[q..dot - 1].trim_matches('`');
            qualified = format!("{}.{qualified}", schema.to_ascii_lowercase());
        }
    }
    unknown_function_error(&qualified)
}

/// TiDB-shaped 1305 error for an unknown function name.
fn unknown_function_error(name: &str) -> Error {
    Error::new(
        ERR_UNKNOWN_FUNCTION,
        format!("FUNCTION {} does not exist", name.to_ascii_lowercase()),
    )
}

fn reject_describe_column_syntax(sql: &str) -> Result<()> {
    let bytes = sql.as_bytes();
    let mut i = skip_ws_and_comments(bytes, 0);
    let kw_len = if keyword_at(bytes, i, "DESCRIBE") {
        "DESCRIBE".len()
    } else if keyword_at(bytes, i, "DESC") {
        "DESC".len()
    } else {
        return Ok(());
    };
    i = skip_ws_and_comments(bytes, i + kw_len);
    // `DESC TABLE t` / `DESC SELECT …` are not column descriptions.
    if keyword_at(bytes, i, "TABLE") {
        return Ok(());
    }
    let (table, end) = read_ident(bytes, i);
    if table.is_empty() || table.as_bytes()[0].is_ascii_digit() || starts_statement(&table) {
        return Ok(());
    }
    let mut i = end;
    let after_first = skip_ws_and_comments(bytes, i);
    if after_first < bytes.len() && bytes[after_first] == b'.' {
        let (second, second_end) = read_ident(bytes, skip_ws_and_comments(bytes, after_first + 1));
        if second.is_empty() {
            return Ok(());
        }
        i = second_end;
    }
    let token = skip_ws_and_comments(bytes, i);
    let Some(&first) = bytes.get(token) else {
        return Ok(());
    };
    if first == b';' {
        return Ok(());
    }
    // `DESC FORMAT='brief' …` / `DESC ANALYZE …`: the leading word is an
    // EXPLAIN modifier, not a table.
    if first == b'=' {
        return Ok(());
    }
    // The offending token and its 0-based end offset.
    let (error_at, token_end) = match first {
        b'\'' | b'"' => (token, skip_quoted(bytes, token)),
        b'`' => {
            // Backtick-quoted column: valid, but `DESC t `c`x` is not.
            let col_end = skip_quoted(bytes, token);
            let after = skip_ws_and_comments(bytes, col_end);
            match bytes.get(after) {
                None | Some(b';') | Some(b'=') => return Ok(()),
                Some(_) => (after, after + 1),
            }
        }
        byte if is_ident_byte(byte) => {
            let mut ident_end = token;
            while ident_end < bytes.len() && is_ident_byte(bytes[ident_end]) {
                ident_end += 1;
            }
            match bytes.get(ident_end) {
                // `DESC FORMAT='brief' …` / `DESC ANALYZE …` are EXPLAIN forms,
                // not a table followed by a column.
                None | Some(b';') | Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r')
                | Some(b'=') => {
                    return Ok(());
                }
                Some(_) => (ident_end, ident_end + 1),
            }
        }
        _ => (token, token + 1),
    };
    let near = sql[error_at..].trim_end();
    let near = near.trim_end_matches(';').trim_end();
    // TiDB (MySQL) reports the 1-based column of the token's last byte.
    let col = token_end;
    Err(Error::new(
        ERR_PARSE_ERROR,
        format!(
            // TiDB's mysql err message keeps a trailing space after the quote.
            "You have an error in your SQL syntax; check the manual that corresponds to your TiDB version for the right syntax to use line 1 column {col} near \"{near};\" "
        ),
    ))
}

/// sqlparser rejects TiDB `CREATE/DROP BINDING`; replace with `SET NAMES` placeholders.
fn extract_binding_ddl(sql: &str) -> Result<(String, Vec<Option<Statement>>)> {
    let bytes = sql.as_bytes();
    let mut out = String::new();
    let mut ops = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "CREATE") {
            let after = skip_ws(bytes, i + "CREATE".len());
            let global = keyword_at(bytes, after, "GLOBAL");
            let after_scope = skip_binding_scope(bytes, after);
            if keyword_at(bytes, after_scope, "BINDING") {
                let (stmt, end) =
                    parse_create_binding(bytes, after_scope + "BINDING".len(), global)?;
                out.push_str("SET NAMES '__sealdb_binding__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
        }
        if keyword_at(bytes, i, "SET") {
            let after = skip_ws(bytes, i + "SET".len());
            if keyword_at(bytes, after, "BINDING") {
                let after_binding = skip_ws(bytes, after + "BINDING".len());
                let qualified = if keyword_at(bytes, after_binding, "DISABLED") {
                    Some((false, after_binding + "DISABLED".len()))
                } else if keyword_at(bytes, after_binding, "ENABLED") {
                    Some((true, after_binding + "ENABLED".len()))
                } else {
                    None
                };
                if let Some((enabled, after_kw)) = qualified {
                    let after_for = skip_ws(bytes, after_kw);
                    if keyword_at(bytes, after_for, "FOR") {
                        let (original, end) =
                            take_sql_until_semicolon(bytes, after_for + "FOR".len());
                        out.push_str("SET NAMES '__sealdb_binding__'");
                        ops.push(Some(Statement::SetBinding(SetBindingStmt {
                            original_sql: original.trim().to_string(),
                            enabled,
                        })));
                        i = end;
                        continue;
                    }
                }
            }
        }
        if keyword_at(bytes, i, "DROP") {
            let after = skip_ws(bytes, i + "DROP".len());
            let global = keyword_at(bytes, after, "GLOBAL");
            let after_scope = skip_binding_scope(bytes, after);
            if keyword_at(bytes, after_scope, "BINDING") {
                let (stmt, end) = parse_drop_binding(bytes, after_scope + "BINDING".len(), global)?;
                out.push_str("SET NAMES '__sealdb_binding__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    Ok((out, ops))
}

fn skip_binding_scope(bytes: &[u8], i: usize) -> usize {
    if keyword_at(bytes, i, "GLOBAL") || keyword_at(bytes, i, "SESSION") {
        let kw = if keyword_at(bytes, i, "GLOBAL") {
            "GLOBAL"
        } else {
            "SESSION"
        };
        return skip_ws(bytes, i + kw.len());
    }
    i
}

fn parse_create_binding(bytes: &[u8], mut i: usize, global: bool) -> Result<(Statement, usize)> {
    i = skip_ws(bytes, i);
    if keyword_at(bytes, i, "FROM") {
        // `CREATE … BINDING FROM HISTORY USING PLAN DIGEST '<digest>'`.
        i = skip_ws(bytes, i + "FROM".len());
        if !keyword_at(bytes, i, "HISTORY") {
            return Err(Error::unsupported("CREATE BINDING FROM without HISTORY"));
        }
        i = skip_ws(bytes, i + "HISTORY".len());
        if !keyword_at(bytes, i, "USING") {
            return Err(Error::unsupported(
                "CREATE BINDING FROM HISTORY without USING",
            ));
        }
        i = skip_ws(bytes, i + "USING".len());
        if !keyword_at(bytes, i, "PLAN") {
            return Err(Error::unsupported(
                "CREATE BINDING FROM HISTORY without PLAN",
            ));
        }
        i = skip_ws(bytes, i + "PLAN".len());
        if !keyword_at(bytes, i, "DIGEST") {
            return Err(Error::unsupported(
                "CREATE BINDING FROM HISTORY without DIGEST",
            ));
        }
        i = skip_ws(bytes, i + "DIGEST".len());
        let (digest, end) = take_string_literal(bytes, i)
            .ok_or_else(|| Error::unsupported("CREATE BINDING FROM HISTORY digest"))?;
        return Ok((
            Statement::CreateBinding(CreateBindingStmt {
                original_sql: String::new(),
                bind_sql: String::new(),
                global,
                plan_digest: Some(digest),
            }),
            end,
        ));
    }
    if !keyword_at(bytes, i, "FOR") {
        return Err(Error::unsupported("CREATE BINDING without FOR"));
    }
    i = skip_ws(bytes, i + "FOR".len());
    let (original, using_at) = take_sql_until_keyword(bytes, i, "USING")
        .ok_or_else(|| Error::unsupported("CREATE BINDING without USING"))?;
    i = skip_ws(bytes, using_at + "USING".len());
    let (bind_sql, end) = take_sql_until_semicolon(bytes, i);
    let original_sql = original.trim().to_string();
    let bind_sql = bind_sql.trim().to_string();
    if original_sql.is_empty() || bind_sql.is_empty() {
        return Err(Error::unsupported("CREATE BINDING with empty SQL"));
    }
    Ok((
        Statement::CreateBinding(CreateBindingStmt {
            original_sql,
            bind_sql,
            global,
            plan_digest: None,
        }),
        end,
    ))
}

/// Parse a single- or double-quoted string literal starting at `i`.
fn take_string_literal(bytes: &[u8], mut i: usize) -> Option<(String, usize)> {
    i = skip_ws(bytes, i);
    let quote = *bytes.get(i)?;
    if quote != b'\'' && quote != b'"' {
        return None;
    }
    let end = skip_quoted(bytes, i);
    let text = String::from_utf8_lossy(&bytes[i + 1..end.saturating_sub(1)]).into_owned();
    let end = skip_ws(bytes, end);
    let end = if bytes.get(end) == Some(&b';') {
        end + 1
    } else {
        end
    };
    Some((text, end))
}

fn parse_drop_binding(bytes: &[u8], mut i: usize, global: bool) -> Result<(Statement, usize)> {
    i = skip_ws(bytes, i);
    if keyword_at(bytes, i, "FOR") {
        i = skip_ws(bytes, i + "FOR".len());
    }
    if keyword_at(bytes, i, "SQL") {
        // `DROP … BINDING FOR SQL DIGEST '<digest>'`.
        i = skip_ws(bytes, i + "SQL".len());
        if !keyword_at(bytes, i, "DIGEST") {
            return Err(Error::unsupported("DROP BINDING FOR SQL without DIGEST"));
        }
        i = skip_ws(bytes, i + "DIGEST".len());
        let (digest, end) = take_string_literal(bytes, i)
            .ok_or_else(|| Error::unsupported("DROP BINDING digest"))?;
        return Ok((
            Statement::DropBinding(DropBindingStmt {
                original_sql: String::new(),
                sql_digest: Some(digest),
                global,
            }),
            end,
        ));
    }
    // `DROP … BINDING FOR <sql> [USING <sql>]`: the optional USING clause only
    // narrows the match by bind SQL, so keep the original SQL and drop the rest.
    let (original, end) = match take_sql_until_keyword(bytes, i, "USING") {
        Some((original, using_at)) => {
            let (_, end) = take_sql_until_semicolon(bytes, using_at + "USING".len());
            (original, end)
        }
        None => take_sql_until_semicolon(bytes, i),
    };
    let original_sql = original.trim().to_string();
    if original_sql.is_empty() {
        return Err(Error::unsupported("DROP BINDING with empty SQL"));
    }
    Ok((
        Statement::DropBinding(DropBindingStmt {
            original_sql,
            sql_digest: None,
            global,
        }),
        end,
    ))
}

/// Scan SQL text from `start` until a top-level `keyword` (not inside quotes).
fn take_sql_until_keyword(bytes: &[u8], start: usize, keyword: &str) -> Option<(String, usize)> {
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' || b == b'"' || b == b'`' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if keyword_at(bytes, i, keyword) {
            let sql = String::from_utf8_lossy(&bytes[start..i]).into_owned();
            return Some((sql, i));
        }
        i += 1;
    }
    None
}

fn take_sql_until_semicolon(bytes: &[u8], start: usize) -> (String, usize) {
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' || b == b'"' || b == b'`' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if b == b';' {
            let sql = String::from_utf8_lossy(&bytes[start..i]).into_owned();
            return (sql, i);
        }
        i += 1;
    }
    (
        String::from_utf8_lossy(&bytes[start..]).into_owned(),
        bytes.len(),
    )
}

/// A LIMIT/OFFSET literal beyond `u64::MAX` is a TiDB syntax error at the
/// literal; sqlparser parses it as an arbitrary number and lowering would
/// otherwise surface Rust's `ParseIntError` text.
fn reject_overflow_limit_offset(sql: &str) -> Result<()> {
    let bytes = sql.as_bytes();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            i += 1;
            continue;
        }
        let kw_match = if keyword_at(bytes, i, "LIMIT") {
            Some("LIMIT".len())
        } else if keyword_at(bytes, i, "OFFSET") {
            Some("OFFSET".len())
        } else {
            None
        };
        if let Some(kw_len) = kw_match {
            let start = skip_ws(bytes, i + kw_len);
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end > start && sql[start..end].parse::<u64>().is_err() {
                return Err(tidb_syntax_error_at(sql, start));
            }
            i = end.max(i + kw_len);
            continue;
        }
        i += 1;
    }
    Ok(())
}

/// TiDB accepts `SELECT … LIMIT … UNION SELECT …` syntactically but rejects a
/// per-arm LIMIT without parentheses with errno 1221 (MySQL ER_WRONG_USAGE).
fn reject_union_arm_limit(sql: &str) -> Result<()> {
    let bytes = sql.as_bytes();
    // Per paren depth: has an unterminated per-arm LIMIT been seen at this level?
    let mut limit_at_depth: Vec<bool> = vec![false];
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b'\'' | b'"' | b'`' => {
                i = skip_quoted(bytes, i);
                continue;
            }
            b'(' => {
                depth += 1;
                if limit_at_depth.len() <= depth {
                    limit_at_depth.push(false);
                }
            }
            b')' => {
                limit_at_depth[depth] = false;
                depth = depth.saturating_sub(1);
            }
            b';' => {
                limit_at_depth.iter_mut().for_each(|f| *f = false);
            }
            _ if keyword_at(bytes, i, "LIMIT") => {
                limit_at_depth[depth] = true;
                i += "LIMIT".len();
                continue;
            }
            _ if keyword_at(bytes, i, "UNION") => {
                if limit_at_depth[depth] {
                    return Err(Error::new(
                        ERR_INCORRECT_USAGE,
                        "Incorrect usage of UNION and LIMIT",
                    ));
                }
                i += "UNION".len();
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    Ok(())
}

fn skip_quoted(bytes: &[u8], i: usize) -> usize {
    let quote = bytes[i];
    let mut j = i + 1;
    while j < bytes.len() {
        if bytes[j] == quote {
            // MySQL escaped quote by doubling.
            if j + 1 < bytes.len() && bytes[j + 1] == quote {
                j += 2;
                continue;
            }
            return j + 1;
        }
        if bytes[j] == b'\\' && j + 1 < bytes.len() {
            j += 2;
            continue;
        }
        j += 1;
    }
    bytes.len()
}

fn rewrite_show_create_database(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 16);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "SHOW") {
            let after_show = skip_ws(bytes, i + "SHOW".len());
            if keyword_at(bytes, after_show, "CREATE") {
                let after_create = skip_ws(bytes, after_show + "CREATE".len());
                if keyword_at(bytes, after_create, "DATABASE")
                    || keyword_at(bytes, after_create, "SCHEMA")
                {
                    let kw_len = if keyword_at(bytes, after_create, "DATABASE") {
                        "DATABASE".len()
                    } else {
                        "SCHEMA".len()
                    };
                    let after_kw = skip_ws(bytes, after_create + kw_len);
                    let (name, end) = read_ident(bytes, after_kw);
                    if !name.is_empty() {
                        out.push_str("SHOW CREATE TABLE `");
                        out.push_str(SHOW_CREATE_DB_SCHEMA);
                        out.push_str("`.`");
                        out.push_str(&name);
                        out.push('`');
                        i = end;
                        continue;
                    }
                }
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

fn read_ident(bytes: &[u8], mut i: usize) -> (String, usize) {
    if i < bytes.len() && (bytes[i] == b'`' || bytes[i] == b'\'' || bytes[i] == b'"') {
        let q = bytes[i];
        i += 1;
        let start = i;
        while i < bytes.len() && bytes[i] != q {
            i += 1;
        }
        let name = String::from_utf8_lossy(&bytes[start..i]).into_owned();
        if i < bytes.len() {
            i += 1;
        }
        return (name, i);
    }
    let start = i;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    (String::from_utf8_lossy(&bytes[start..i]).into_owned(), i)
}

/// Resource group name after `CREATE|DROP|ALTER RESOURCE GROUP`, skipping the
/// optional `IF NOT EXISTS` / `IF EXISTS` prefix.
fn parse_resource_group_name(
    bytes: &[u8],
    mut pos: usize,
    allow_if_not_exists: bool,
) -> (String, usize) {
    pos = skip_ws(bytes, pos);
    if keyword_at(bytes, pos, "IF") {
        let after_if = skip_ws(bytes, pos + "IF".len());
        if allow_if_not_exists && keyword_at(bytes, after_if, "NOT") {
            let after_not = skip_ws(bytes, after_if + "NOT".len());
            if keyword_at(bytes, after_not, "EXISTS") {
                pos = skip_ws(bytes, after_not + "EXISTS".len());
            }
        } else if keyword_at(bytes, after_if, "EXISTS") {
            pos = skip_ws(bytes, after_if + "EXISTS".len());
        }
    }
    read_ident(bytes, pos)
}

const DESC_COL_MARKER: &str = "__sealdb_desc_col__";

/// Keywords that begin a statement, so `EXPLAIN <kw>` is never a table name.
fn starts_statement(word: &str) -> bool {
    const KEYWORDS: &[&str] = &[
        "SELECT",
        "INSERT",
        "REPLACE",
        "UPDATE",
        "DELETE",
        "WITH",
        "ANALYZE",
        "TABLE",
        "VALUES",
        "SET",
        "CREATE",
        "DROP",
        "ALTER",
        "TRUNCATE",
        "SHOW",
        "EXPLAIN",
        "DESC",
        "DESCRIBE",
        "USE",
        "BEGIN",
        "COMMIT",
        "ROLLBACK",
        "LOAD",
        "DO",
        "EXECUTE",
        "PREPARE",
        "GRANT",
        "REVOKE",
        "FLUSH",
        "SHUTDOWN",
        "KILL",
        "CALL",
        "CHECK",
        "RENAME",
        "ADMIN",
        "SPLIT",
        "TRACE",
        "BACKUP",
        "RESTORE",
        "LOCK",
        "UNLOCK",
        "START",
        "SAVEPOINT",
        "RELEASE",
        "PURGE",
        "CHANGE",
        "IMPORT",
    ];
    KEYWORDS.iter().any(|kw| kw.eq_ignore_ascii_case(word))
}

/// TiDB parses `EXPLAIN|DESC|DESCRIBE tbl col` as `ShowStmt{ShowColumns, Table,
/// Column}`; sqlparser stops after the table name. Move the column into the
/// schema slot and re-attach it in [`decode_describe_column`].
fn rewrite_describe_column(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut i = 0;
    while i < bytes.len() {
        let at_start = {
            let trimmed = out.trim_end();
            trimmed.is_empty() || trimmed.ends_with(';')
        };
        if at_start {
            let kw_len = if keyword_at(bytes, i, "DESCRIBE") {
                Some("DESCRIBE".len())
            } else if keyword_at(bytes, i, "DESC") {
                Some("DESC".len())
            } else if keyword_at(bytes, i, "EXPLAIN") {
                Some("EXPLAIN".len())
            } else {
                None
            };
            if let Some(kw_len) = kw_len
                && let Some((table, column, end)) = describe_column_tokens(bytes, i + kw_len)
            {
                out.push_str("SHOW COLUMNS FROM `");
                out.push_str(DESC_COL_MARKER);
                out.push_str(&escape_backticks(&column));
                out.push_str("`.`");
                out.push_str(&escape_backticks(&table));
                out.push('`');
                i = end;
                continue;
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

/// Match `<table>[.<db>] <column>` up to end of statement.
fn describe_column_tokens(bytes: &[u8], mut i: usize) -> Option<(String, String, usize)> {
    i = skip_ws(bytes, i);
    let (first, end) = read_ident(bytes, i);
    if first.is_empty() || first.as_bytes()[0].is_ascii_digit() || starts_statement(&first) {
        return None;
    }
    let mut table = first;
    let mut end = end;
    let after_first = skip_ws(bytes, end);
    if after_first < bytes.len() && bytes[after_first] == b'.' {
        let (second, second_end) = read_ident(bytes, skip_ws(bytes, after_first + 1));
        if second.is_empty() {
            return None;
        }
        table = format!("{table}.{second}");
        end = second_end;
    }
    let (column, end) = read_ident(bytes, skip_ws(bytes, end));
    if column.is_empty() || column.as_bytes()[0].is_ascii_digit() {
        return None;
    }
    let after = skip_ws(bytes, end);
    if after < bytes.len() && bytes[after] != b';' {
        return None;
    }
    Some((table, column, end))
}

fn decode_describe_column(show: &mut ShowStmt) {
    let Some(table) = show.table.as_mut() else {
        return;
    };
    let Some(encoded) = table
        .schema
        .as_deref()
        .and_then(|schema| schema.strip_prefix(DESC_COL_MARKER))
    else {
        return;
    };
    show.column = Some(encoded.replace("``", "`"));
    if let Some((db, name)) = table.name.split_once('.') {
        table.schema = Some(db.to_string());
        table.name = name.to_string();
    } else {
        table.schema = None;
    }
}

fn rewrite_show_index(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 24);
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "SHOW") {
            let after_show = skip_ws(bytes, i + "SHOW".len());
            let (kw, kw_len) = if keyword_at(bytes, after_show, "INDEXES") {
                ("INDEXES", "INDEXES".len())
            } else if keyword_at(bytes, after_show, "INDEX") {
                ("INDEX", "INDEX".len())
            } else if keyword_at(bytes, after_show, "KEYS") {
                ("KEYS", "KEYS".len())
            } else {
                ("", 0)
            };
            if !kw.is_empty() {
                let after_kw = skip_ws(bytes, after_show + kw_len);
                let after_from = if keyword_at(bytes, after_kw, "FROM") {
                    skip_ws(bytes, after_kw + "FROM".len())
                } else if keyword_at(bytes, after_kw, "IN") {
                    skip_ws(bytes, after_kw + "IN".len())
                } else {
                    after_kw
                };
                let (first, mut end) = read_ident(bytes, after_from);
                if !first.is_empty() {
                    let mut name = first;
                    let after_first = skip_ws(bytes, end);
                    if after_first < bytes.len() && bytes[after_first] == b'.' {
                        let (second, second_end) =
                            read_ident(bytes, skip_ws(bytes, after_first + 1));
                        if !second.is_empty() {
                            name = format!("{name}.{second}");
                            end = second_end;
                        }
                    }
                    out.push_str("SHOW COLUMNS FROM `");
                    out.push_str(SHOW_INDEX_SCHEMA);
                    out.push_str("`.`");
                    out.push_str(&name);
                    out.push('`');
                    i = end;
                    continue;
                }
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

fn decode_show_index(show: &mut ShowStmt) {
    let Some(table) = show.table.as_mut() else {
        return;
    };
    if !table
        .schema
        .as_deref()
        .is_some_and(|schema| schema.eq_ignore_ascii_case(SHOW_INDEX_SCHEMA))
    {
        return;
    }
    show.kind = ShowStmtKind::Index;
    if let Some((db, name)) = table.name.split_once('.') {
        table.schema = Some(db.to_string());
        table.name = name.to_string();
    } else {
        table.schema = None;
    }
}

/// sqlparser rejects MySQL `SELECT … INTO OUTFILE|DUMPFILE 'path'`. Strip the
/// clause so parsing succeeds and report whether the lowered statement must
/// require the `FILE` privilege before executing anything.
fn rewrite_into_outfile(sql: &str) -> (String, bool) {
    let bytes = sql.as_bytes();
    let first = skip_ws_and_comments(bytes, 0);
    if !keyword_at(bytes, first, "SELECT") {
        return (sql.to_string(), false);
    }
    let mut i = first;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' | b'`' => {
                i = skip_quoted(bytes, i);
                continue;
            }
            b'-' if i + 1 < bytes.len() && bytes[i + 1] == b'-' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
            _ => {}
        }
        if keyword_at(bytes, i, "INTO") {
            let after_into = skip_ws(bytes, i + "INTO".len());
            let kw_len = if keyword_at(bytes, after_into, "OUTFILE") {
                "OUTFILE".len()
            } else if keyword_at(bytes, after_into, "DUMPFILE") {
                "DUMPFILE".len()
            } else {
                0
            };
            if kw_len > 0 {
                let after_kw = skip_ws(bytes, after_into + kw_len);
                if after_kw < bytes.len() && (bytes[after_kw] == b'\'' || bytes[after_kw] == b'"') {
                    let end = skip_quoted(bytes, after_kw);
                    let head = sql[..i].trim_end();
                    let tail = sql[end..].trim_start();
                    let tail = tail.strip_prefix(';').unwrap_or(tail).trim_start();
                    if tail.is_empty() {
                        return (head.to_string(), true);
                    }
                    return (format!("{head} {tail}"), true);
                }
            }
        }
        i += 1;
    }
    (sql.to_string(), false)
}

fn rewrite_show_grants(sql: &str) -> Result<String> {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "SHOW") {
            let after_show = skip_ws(bytes, i + "SHOW".len());
            if keyword_at(bytes, after_show, "GRANTS") {
                let after_grants = skip_ws(bytes, after_show + "GRANTS".len());
                let (marker, end) = if keyword_at(bytes, after_grants, "FOR") {
                    let after_for = skip_ws(bytes, after_grants + "FOR".len());
                    if keyword_at(bytes, after_for, "CURRENT_USER") {
                        let after_user = after_for + "CURRENT_USER".len();
                        let after_user = if after_user < bytes.len() && bytes[after_user] == b'(' {
                            skip_ws(bytes, after_user + 1).max(after_user)
                                + usize::from(
                                    skip_ws(bytes, after_user + 1) < bytes.len()
                                        && bytes[skip_ws(bytes, after_user + 1)] == b')',
                                )
                        } else {
                            after_user
                        };
                        (SHOW_GRANT_CURRENT_MARKER.to_string(), after_user)
                    } else {
                        let (user, end) = parse_user_identity_bytes(bytes, after_for)?;
                        (
                            format!("{SHOW_GRANT_PREFIX}{}@{}__", user.username, user.hostname),
                            end,
                        )
                    }
                } else {
                    (SHOW_GRANT_MARKER.to_string(), after_grants)
                };
                // `SHOW GRANTS … USING role_list`: carry the roles in the
                // marker (they are resolved after the SQL parser returns).
                let mut end = end;
                let after_grants = skip_ws(bytes, end);
                let marker = if keyword_at(bytes, after_grants, "USING") {
                    let mut j = skip_ws(bytes, after_grants + "USING".len());
                    let mut roles = Vec::new();
                    loop {
                        let (role, next) = parse_user_identity_bytes(bytes, j)?;
                        roles.push(format!(
                            "{}@{}",
                            encode_marker_part(&role.username),
                            encode_marker_part(&role.hostname)
                        ));
                        j = skip_ws(bytes, next);
                        if j < bytes.len() && bytes[j] == b',' {
                            j = skip_ws(bytes, j + 1);
                            continue;
                        }
                        break;
                    }
                    end = j;
                    format!("{marker}{SHOW_GRANT_USING_MARKER}{}", roles.join(","))
                } else {
                    marker
                };
                out.push_str("DESC `");
                out.push_str(&marker);
                out.push('`');
                i = end;
                continue;
            }
        }
        out.push(sql[i..].chars().next().unwrap());
        i += sql[i..].chars().next().unwrap().len_utf8();
    }
    Ok(out)
}

fn decode_show_grants(show: &mut ShowStmt) {
    let Some(table) = show.table.as_ref() else {
        return;
    };
    let raw = table.name.clone();
    // `SHOW GRANTS … USING r1, r2` appends the encoded role list to the marker.
    let (name, using_roles) = match raw.split_once(SHOW_GRANT_USING_MARKER) {
        Some((base, roles)) => {
            let parsed = roles
                .split(',')
                .filter_map(|role| {
                    let (user, host) = role.split_once('@')?;
                    Some(UserIdentity::new(
                        decode_marker_part(user),
                        decode_marker_part(host),
                    ))
                })
                .collect();
            (base.to_string(), parsed)
        }
        None => (raw, Vec::new()),
    };
    if name == SHOW_GRANT_MARKER {
        show.kind = ShowStmtKind::Grants;
        show.table = None;
        show.user = None;
        show.using_roles = using_roles;
        return;
    }
    if name == SHOW_GRANT_CURRENT_MARKER {
        show.kind = ShowStmtKind::Grants;
        show.table = None;
        // Empty identity = `CURRENT_USER()` (resolved to the caller at run time).
        show.user = Some(UserIdentity::new("", ""));
        show.using_roles = using_roles;
        return;
    }
    if let Some(rest) = name
        .strip_prefix(SHOW_GRANT_PREFIX)
        .and_then(|s| s.strip_suffix("__"))
        && let Some((user, host)) = rest.split_once('@')
    {
        show.kind = ShowStmtKind::Grants;
        show.table = None;
        show.user = Some(UserIdentity::new(
            decode_marker_part(user),
            decode_marker_part(host),
        ));
        show.using_roles = using_roles;
    }
}

/// Escape the characters that structure the encoded `USING` role list.
fn encode_marker_part(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '%' => out.push_str("%25"),
            '@' => out.push_str("%40"),
            ',' => out.push_str("%2C"),
            '`' => out.push_str("%60"),
            _ => out.push(c),
        }
    }
    out
}

fn decode_marker_part(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '%' {
            let hex: String = chars.by_ref().take(2).collect();
            if hex.len() == 2
                && let Ok(value) = u8::from_str_radix(&hex, 16)
            {
                out.push(value as char);
                continue;
            }
            out.push('%');
            out.push_str(&hex);
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_user_identity_bytes(bytes: &[u8], i: usize) -> Result<(UserIdentity, usize)> {
    let (user, after_user) = parse_quoted_or_ident(bytes, i)?;
    let i = skip_ws(bytes, after_user);
    if i < bytes.len() && bytes[i] == b'@' {
        let (host, end) = parse_quoted_or_ident(bytes, skip_ws(bytes, i + 1))?;
        return Ok((UserIdentity::new(user, host), end));
    }
    Ok((UserIdentity::new(user, "%"), after_user))
}

fn parse_quoted_or_ident(bytes: &[u8], i: usize) -> Result<(String, usize)> {
    if i >= bytes.len() {
        return Err(Error::new(ERR_PARSE_ERROR, "missing user identity"));
    }
    let quote = bytes[i];
    if quote == b'\'' || quote == b'"' || quote == b'`' {
        let mut j = i + 1;
        while j < bytes.len() && bytes[j] != quote {
            j += 1;
        }
        if j >= bytes.len() {
            return Err(Error::new(ERR_PARSE_ERROR, "unclosed user identity"));
        }
        return Ok((
            String::from_utf8_lossy(&bytes[i + 1..j]).into_owned(),
            j + 1,
        ));
    }
    let mut j = i;
    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
        j += 1;
    }
    if j == i {
        return Err(Error::new(ERR_PARSE_ERROR, "missing user identity"));
    }
    Ok((String::from_utf8_lossy(&bytes[i..j]).into_owned(), j))
}

fn lower_analyze(analyze: &sqlparser::ast::Analyze) -> Result<Statement> {
    // gaps: ANALYZE NOSCAN, COMPUTE STATISTICS.
    if analyze.noscan || analyze.cache_metadata {
        return Err(Error::unsupported("ANALYZE option"));
    }
    // Parenthesized PostgreSQL-style `ANALYZE t (c)` is not TiDB syntax (TiDB
    // spells it `ANALYZE TABLE t COLUMNS c`, stripped before parsing).
    if !analyze.columns.is_empty() {
        return Err(Error::unsupported("ANALYZE columns"));
    }
    let table = analyze
        .table_name
        .as_ref()
        .ok_or_else(|| Error::unsupported("ANALYZE without table"))?;
    let partitions = analyze
        .partitions
        .as_ref()
        .map(|parts| {
            parts
                .iter()
                .filter_map(|part| match part {
                    Expr::Identifier(ident) => Some(ident.value.clone()),
                    Expr::Value(value) => match &value.value {
                        Value::SingleQuotedString(name)
                        | Value::DoubleQuotedString(name)
                        | Value::SingleQuotedByteStringLiteral(name)
                        | Value::DoubleQuotedByteStringLiteral(name) => Some(name.clone()),
                        Value::Number(name, _) => Some(name.clone()),
                        _ => None,
                    },
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Statement::AnalyzeTable(AnalyzeTableStmt {
        table: object_table_name(table)?,
        tables: Vec::new(),
        partitions,
        indexes: Vec::new(),
        columns: Vec::new(),
        bucket_count: None,
        topn_count: None,
    }))
}

fn lower_grant(grant: &Grant) -> Result<Statement> {
    // WITH GRANT OPTION stored on the grant entry. Gaps: IDENTIFIED BY,
    // column grants.
    if grant.as_grantor.is_some() || grant.granted_by.is_some() || grant.current_grants.is_some() {
        return Err(Error::unsupported("GRANT option"));
    }
    Ok(Statement::Grant(GrantStmt {
        privs: lower_privileges(&grant.privileges)?,
        level: lower_grant_objects(grant.objects.as_ref())?,
        users: lower_grantees(&grant.grantees)?,
        with_grant: grant.with_grant_option,
        dynamic_privs: Vec::new(),
        auth: None,
        require: None,
    }))
}

fn lower_revoke(revoke: &Revoke) -> Result<Statement> {
    if revoke.granted_by.is_some() || revoke.cascade.is_some() {
        return Err(Error::unsupported("REVOKE option"));
    }
    Ok(Statement::Revoke(RevokeStmt {
        privs: lower_privileges(&revoke.privileges)?,
        level: lower_grant_objects(revoke.objects.as_ref())?,
        users: lower_grantees(&revoke.grantees)?,
        grant_option: revoke.grant_option_for,
        dynamic_privs: Vec::new(),
    }))
}

fn lower_privileges(privs: &Privileges) -> Result<Vec<PrivElem>> {
    match privs {
        Privileges::All { .. } => Ok(vec![PrivElem {
            tp: PrivilegeType::ALL,
            cols: Vec::new(),
        }]),
        Privileges::Actions(actions) => {
            let mut out = Vec::new();
            for action in actions {
                out.push(lower_priv_elem(action)?);
            }
            if out.is_empty() {
                return Err(Error::unsupported("GRANT without privilege"));
            }
            Ok(out)
        }
    }
}

fn lower_priv_elem(action: &Action) -> Result<PrivElem> {
    match action {
        Action::Select { columns } => Ok(PrivElem {
            tp: PrivilegeType::SELECT,
            cols: lower_priv_columns(columns.as_ref())?,
        }),
        Action::Insert { columns } => Ok(PrivElem {
            tp: PrivilegeType::INSERT,
            cols: lower_priv_columns(columns.as_ref())?,
        }),
        Action::Update { columns } => Ok(PrivElem {
            tp: PrivilegeType::UPDATE,
            cols: lower_priv_columns(columns.as_ref())?,
        }),
        Action::Delete => Ok(PrivElem {
            tp: PrivilegeType::DELETE,
            cols: Vec::new(),
        }),
        Action::Create { obj_type } if obj_type.is_none() => Ok(PrivElem {
            tp: PrivilegeType::CREATE,
            cols: Vec::new(),
        }),
        Action::Drop => Ok(PrivElem {
            tp: PrivilegeType::DROP,
            cols: Vec::new(),
        }),
        Action::Role { .. } => Err(Error::unsupported("GRANT ROLE")),
        other => Err(Error::unsupported(format!("privilege {other}"))),
    }
}

fn lower_priv_columns(columns: Option<&Vec<sqlparser::ast::Ident>>) -> Result<Vec<String>> {
    let Some(cols) = columns else {
        return Ok(Vec::new());
    };
    Ok(cols.iter().map(|c| c.value.clone()).collect())
}

fn lower_grant_objects(objects: Option<&GrantObjects>) -> Result<GrantLevel> {
    let Some(GrantObjects::Tables(names)) = objects else {
        return Err(Error::unsupported("GRANT object type"));
    };
    if names.len() != 1 {
        return Err(Error::unsupported("GRANT multiple objects"));
    }
    let parts = object_name_parts(&names[0])?;
    match parts.as_slice() {
        [a, b] if a == "*" && b == "*" => Ok(GrantLevel {
            level: GrantLevelType::Global,
            db_name: String::new(),
            table_name: String::new(),
        }),
        [a, b] if b == "*" => Ok(GrantLevel {
            level: GrantLevelType::DB,
            db_name: a.clone(),
            table_name: String::new(),
        }),
        [a, b] => Ok(GrantLevel {
            level: GrantLevelType::Table,
            db_name: a.clone(),
            table_name: b.clone(),
        }),
        [a] if a == "*" => Ok(GrantLevel {
            level: GrantLevelType::DB,
            db_name: String::new(),
            table_name: String::new(),
        }),
        [a] => Ok(GrantLevel {
            level: GrantLevelType::Table,
            db_name: String::new(),
            table_name: a.clone(),
        }),
        _ => Err(Error::unsupported("GRANT level")),
    }
}

fn lower_grantees(grantees: &[sqlparser::ast::Grantee]) -> Result<Vec<UserIdentity>> {
    if grantees.is_empty() {
        return Err(Error::unsupported("GRANT without user"));
    }
    let mut users = Vec::new();
    for grantee in grantees {
        if !matches!(
            grantee.grantee_type,
            sqlparser::ast::GranteesType::None | sqlparser::ast::GranteesType::User
        ) {
            return Err(Error::unsupported("GRANT ROLE"));
        }
        match &grantee.name {
            Some(GranteeName::UserHost { user, host }) => {
                users.push(UserIdentity::new(user.value.clone(), host.value.clone()));
            }
            Some(GranteeName::ObjectName(name)) => {
                // MySQL: an unquoted `user@host` is one token (`['myuser'@'%']`
                // stays a single quoted user name, host `%`).
                let ident = name
                    .0
                    .last()
                    .and_then(|part| part.as_ident())
                    .ok_or_else(|| Error::unsupported("GRANT user name"))?;
                if ident.quote_style.is_none()
                    && let Some((user, host)) = ident.value.split_once('@')
                {
                    users.push(UserIdentity::new(user, host));
                } else {
                    users.push(UserIdentity::new(ident.value.clone(), "%"));
                }
            }
            None => return Err(Error::unsupported("GRANT PUBLIC")),
        }
    }
    Ok(users)
}

/// sqlparser MySQL dialect does not accept `LOCK IN SHARE MODE`; rewrite
/// it to `FOR SHARE` (same InnoDB shared lock) before parse.
/// sqlparser's MySQL dialect rejects `AS MATERIALIZED`; strip it like
/// PostgreSQL CTE hints and reattach the hint after lowering.
fn rewrite_cte_materialized(sql: &str) -> (String, Vec<(String, CteMaterialize)>) {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut hints = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "AS") {
            let after_as = skip_ws(bytes, i + 2);
            if let Some((hint, paren)) = cte_materialize_at(bytes, after_as) {
                if let Some(name) = cte_name_before(bytes, i) {
                    hints.push((name, hint));
                }
                out.push_str("AS ");
                i = paren;
                continue;
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    (out, hints)
}

fn cte_materialize_at(bytes: &[u8], i: usize) -> Option<(CteMaterialize, usize)> {
    if keyword_at(bytes, i, "NOT") {
        let after_not = skip_ws(bytes, i + 3);
        if keyword_at(bytes, after_not, "MATERIALIZED") {
            let paren = skip_ws(bytes, after_not + "MATERIALIZED".len());
            if paren < bytes.len() && bytes[paren] == b'(' {
                return Some((CteMaterialize::NotMaterialized, paren));
            }
        }
        return None;
    }
    if keyword_at(bytes, i, "MATERIALIZED") {
        let paren = skip_ws(bytes, i + "MATERIALIZED".len());
        if paren < bytes.len() && bytes[paren] == b'(' {
            return Some((CteMaterialize::Materialized, paren));
        }
    }
    None
}

fn cte_name_before(bytes: &[u8], mut i: usize) -> Option<String> {
    while i > 0 && bytes[i - 1].is_ascii_whitespace() {
        i -= 1;
    }
    if i == 0 {
        return None;
    }
    if bytes[i - 1] == b')' {
        let mut depth = 0;
        while i > 0 {
            i -= 1;
            match bytes[i] {
                b')' => depth += 1,
                b'(' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
        }
        while i > 0 && bytes[i - 1].is_ascii_whitespace() {
            i -= 1;
        }
    }
    if i == 0 {
        return None;
    }
    if matches!(bytes[i - 1], b'`' | b'"' | b'\'') {
        let q = bytes[i - 1];
        i -= 1;
        let end = i;
        while i > 0 && bytes[i - 1] != q {
            i -= 1;
        }
        let start = i;
        return Some(String::from_utf8_lossy(&bytes[start..end]).into_owned());
    }
    let end = i;
    while i > 0 && is_ident_byte(bytes[i - 1]) {
        i -= 1;
    }
    let name = String::from_utf8_lossy(&bytes[i..end]).into_owned();
    if name.is_empty() { None } else { Some(name) }
}

fn apply_cte_materialize(stmt: &mut Statement, hints: &mut Vec<(String, CteMaterialize)>) {
    match stmt {
        Statement::Select(select) => apply_with_materialize(&mut select.with, hints),
        Statement::SetOpr(set) => {
            apply_with_materialize(&mut set.with, hints);
            apply_with_materialize(&mut set.first.with, hints);
            for (_, select) in &mut set.rest {
                apply_with_materialize(&mut select.with, hints);
            }
        }
        Statement::Explain(explain) => apply_cte_materialize(&mut explain.stmt, hints),
        _ => {}
    }
}

fn apply_with_materialize(
    with: &mut Option<WithClause>,
    hints: &mut Vec<(String, CteMaterialize)>,
) {
    let Some(with) = with else {
        return;
    };
    for cte in &mut with.ctes {
        if let Some(i) = hints
            .iter()
            .position(|(name, _)| name.eq_ignore_ascii_case(&cte.name))
        {
            cte.materialize = hints.remove(i).1;
        }
    }
}

/// Rewrite MySQL/TiDB unary `! (` to `__sealdb_bang(` (sqlparser has no bang).
/// Expand MySQL executable version comments `/*!NNNNN body */` → ` body `.
/// Conditionally-compiled MySQL options (e.g. `PARTITION BY`) must be real SQL
/// for sqlparser; SealDB always enables them (TiDB/MySQL ≥ 5.1 behavior).
/// TiDB stores clustered-index choices for a primary key as a "T" comment
/// (`/*T![clustered_index] clustered */`) rather than a keyword. Expand it into
/// the keyword that [`rewrite_primary_key_nonclustered`] recognizes.
fn rewrite_tidb_clustered_comment(sql: &str) -> String {
    const PREFIX: &str = "/*T![clustered_index]";
    let lower = sql.to_ascii_lowercase();
    if !lower.contains(&PREFIX.to_ascii_lowercase()) {
        return sql.to_string();
    }
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < bytes.len() {
        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            let q = bytes[i];
            out.push(q as char);
            i += 1;
            while i < bytes.len() {
                let ch = sql[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                if q == b'\'' && ch == '\\' {
                    if let Some(next) = sql[i..].chars().next() {
                        out.push(next);
                        i += next.len_utf8();
                    }
                    continue;
                }
                if ch == q as char {
                    if i < bytes.len() && bytes[i] == q {
                        out.push(q as char);
                        i += 1;
                        continue;
                    }
                    break;
                }
            }
            continue;
        }
        if lower[i..].starts_with(&PREFIX.to_ascii_lowercase())
            && let Some(end) = lower[i..].find("*/")
        {
            let body = &lower[i + PREFIX.len()..i + end];
            if body.contains("nonclustered") {
                out.push_str(" NONCLUSTERED ");
            } else {
                out.push_str(" CLUSTERED ");
            }
            i += end + 2;
            continue;
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Expand TiDB `/*T![global_index] GLOBAL */` into the bare index option so
/// [`strip_tidb_create_table_options`] records the GLOBAL marker again (SHOW
/// CREATE TABLE round-trips indexes this way).
fn rewrite_tidb_global_index_comment(sql: &str) -> String {
    const PREFIX: &str = "/*T![global_index]";
    let lower = sql.to_ascii_lowercase();
    if !lower.contains(&PREFIX.to_ascii_lowercase()) {
        return sql.to_string();
    }
    let prefix = PREFIX.to_ascii_lowercase();
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < bytes.len() {
        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            let q = bytes[i];
            out.push(q as char);
            i += 1;
            while i < bytes.len() {
                let ch = sql[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                if q == b'\'' && ch == '\\' {
                    if let Some(next) = sql[i..].chars().next() {
                        out.push(next);
                        i += next.len_utf8();
                    }
                    continue;
                }
                if ch == q as char {
                    if i < bytes.len() && bytes[i] == q {
                        out.push(q as char);
                        i += 1;
                        continue;
                    }
                    break;
                }
            }
            continue;
        }
        if lower[i..].starts_with(&prefix)
            && let Some(end) = lower[i..].find("*/")
        {
            out.push_str(" GLOBAL ");
            i += end + 2;
            continue;
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Expand TiDB `/*T![affinity] AFFINITY='table' */` into the bare table option
/// so the CREATE/ALTER option extractors can capture it.
fn rewrite_tidb_affinity_comment(sql: &str) -> String {
    const PREFIX: &str = "/*T![affinity]";
    let lower = sql.to_ascii_lowercase();
    if !lower.contains(&PREFIX.to_ascii_lowercase()) {
        return sql.to_string();
    }
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < bytes.len() {
        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            let q = bytes[i];
            out.push(q as char);
            i += 1;
            while i < bytes.len() {
                let ch = sql[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                if q == b'\'' && ch == '\\' {
                    if let Some(next) = sql[i..].chars().next() {
                        out.push(next);
                        i += next.len_utf8();
                    }
                    continue;
                }
                if ch == q as char {
                    if i < bytes.len() && bytes[i] == q {
                        out.push(q as char);
                        i += 1;
                        continue;
                    }
                    break;
                }
            }
            continue;
        }
        if lower[i..].starts_with(&PREFIX.to_ascii_lowercase())
            && let Some(end) = lower[i..].find("*/")
        {
            out.push(' ');
            out.push_str(&sql[i + PREFIX.len()..i + end]);
            out.push(' ');
            i += end + 2;
            continue;
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn rewrite_mysql_version_comments(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    let mut in_sq = false;
    let mut in_dq = false;
    let mut in_bt = false;
    while i < bytes.len() {
        let c = bytes[i];
        if in_sq {
            out.push(sql[i..].chars().next().unwrap());
            i += sql[i..].chars().next().unwrap().len_utf8();
            if c == b'\'' {
                if i < bytes.len() && bytes[i] == b'\'' {
                    out.push('\'');
                    i += 1;
                } else {
                    in_sq = false;
                }
            } else if c == b'\\' && i < bytes.len() {
                out.push(sql[i..].chars().next().unwrap());
                i += sql[i..].chars().next().unwrap().len_utf8();
            }
            continue;
        }
        if in_dq {
            out.push(sql[i..].chars().next().unwrap());
            i += sql[i..].chars().next().unwrap().len_utf8();
            if c == b'"' {
                if i < bytes.len() && bytes[i] == b'"' {
                    out.push('"');
                    i += 1;
                } else {
                    in_dq = false;
                }
            }
            continue;
        }
        if in_bt {
            out.push(sql[i..].chars().next().unwrap());
            i += sql[i..].chars().next().unwrap().len_utf8();
            if c == b'`' {
                in_bt = false;
            }
            continue;
        }
        match c {
            b'\'' => {
                in_sq = true;
                out.push('\'');
                i += 1;
            }
            b'"' => {
                in_dq = true;
                out.push('"');
                i += 1;
            }
            b'`' => {
                in_bt = true;
                out.push('`');
                i += 1;
            }
            b'/' if i + 2 < bytes.len() && bytes[i + 1] == b'*' && bytes[i + 2] == b'!' => {
                // `/*!` or `/*!NNNNN`
                i += 3;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                out.push(' ');
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    let ch = sql[i..].chars().next().unwrap();
                    out.push(ch);
                    i += ch.len_utf8();
                }
                if i + 1 < bytes.len() {
                    i += 2; // skip */
                }
                out.push(' ');
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                // Ordinary block comment — keep verbatim.
                out.push('/');
                out.push('*');
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    let ch = sql[i..].chars().next().unwrap();
                    out.push(ch);
                    i += ch.len_utf8();
                }
                if i + 1 < bytes.len() {
                    out.push('*');
                    out.push('/');
                    i += 2;
                }
            }
            _ => {
                let ch = sql[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

/// Marker smuggled through sqlparser's index `COMMENT` option to record a TiDB
/// `GLOBAL` index (sqlparser has no GLOBAL index option).
const GLOBAL_INDEX_MARKER: &str = "sealdb_global_index";

const INVISIBLE_INDEX_MARKER: &str = "sealdb_invisible_index";

/// Marker comment for TiDB hypothetical indexes (`CREATE INDEX … TYPE HYPO`).
const HYPO_INDEX_MARKER: &str = "sealdb_hypo_index";

/// True when the index options carry [`GLOBAL_INDEX_MARKER`].
fn index_def_global(options: &[sqlparser::ast::IndexOption]) -> bool {
    options.iter().any(|option| {
        matches!(
            option,
            sqlparser::ast::IndexOption::Comment(comment) if comment == GLOBAL_INDEX_MARKER
        )
    })
}

/// True when the index options carry [`INVISIBLE_INDEX_MARKER`].
fn index_def_invisible(options: &[sqlparser::ast::IndexOption]) -> bool {
    options.iter().any(|option| {
        matches!(
            option,
            sqlparser::ast::IndexOption::Comment(comment) if comment == INVISIBLE_INDEX_MARKER
        )
    })
}

/// True when the index options carry [`HYPO_INDEX_MARKER`].
fn index_def_hypo(options: &[sqlparser::ast::IndexOption]) -> bool {
    options.iter().any(|option| {
        matches!(
            option,
            sqlparser::ast::IndexOption::Comment(comment) if comment == HYPO_INDEX_MARKER
        )
    })
}

/// A real `COMMENT '<text>'` index option (the marker comments above are not
/// user-visible comments).
fn index_def_comment(options: &[sqlparser::ast::IndexOption]) -> Option<String> {
    options.iter().find_map(|option| match option {
        sqlparser::ast::IndexOption::Comment(comment)
            if comment != GLOBAL_INDEX_MARKER
                && comment != INVISIBLE_INDEX_MARKER
                && comment != HYPO_INDEX_MARKER =>
        {
            Some(comment.clone())
        }
        _ => None,
    })
}

/// TiDB grammar: `CLUSTERED` / `NONCLUSTERED` is only valid directly after a
/// PRIMARY KEY definition (inline or table level). On a column definition it is
/// a syntax error at that token; on a secondary index TiDB parses it and later
/// rejects it with 8200 in `BuildTableInfo`.
fn validate_create_table_clustered_suffix(sql: &str) -> Result<()> {
    let lower = sql.to_ascii_lowercase();
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' | b'`' => {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == q {
                        if bytes.get(i + 1) == Some(&q) {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b if b.is_ascii_alphabetic() || b == b'_' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                if &lower[start..i] != "create" {
                    continue;
                }
                let mut j = skip_ws(bytes, i);
                if keyword_at(bytes, j, "temporary") {
                    j = skip_ws(bytes, j + "TEMPORARY".len());
                } else if keyword_at(bytes, j, "global") {
                    let after_global = skip_ws(bytes, j + "GLOBAL".len());
                    if keyword_at(bytes, after_global, "temporary") {
                        j = skip_ws(bytes, after_global + "TEMPORARY".len());
                    }
                }
                if !keyword_at(bytes, j, "table") {
                    continue;
                }
                // Skip the (optionally qualified) table name to the body.
                let mut open = j + "TABLE".len();
                while open < bytes.len() && bytes[open] != b'(' && bytes[open] != b';' {
                    open += 1;
                }
                if bytes.get(open) != Some(&b'(') {
                    continue;
                }
                let Some(close) = matching_paren(bytes, open) else {
                    continue;
                };
                validate_clustered_in_table_body(sql, &lower, bytes, open, close)?;
                i = close + 1;
            }
            _ => i += 1,
        }
    }
    Ok(())
}

/// `kind` of a `CREATE TABLE` body item for the CLUSTERED suffix rules.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ClusteredItemKind {
    PrimaryKey,
    SecondaryIndex,
    ForeignKey,
    Column,
}

fn clustered_item_kind(item: &str) -> ClusteredItemKind {
    let mut rest = item.trim_start();
    // `CONSTRAINT <name> PRIMARY KEY …` keeps the primary-key classification.
    if let Some(after) = strip_word_prefix(rest, "constraint") {
        let after = after.trim_start();
        let after = match after.chars().next() {
            Some('`') | Some('"') => {
                let close = after[1..]
                    .find(['`', '"'])
                    .map(|p| p + 2)
                    .unwrap_or(after.len());
                &after[close..]
            }
            _ => {
                let end = after
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
                    .unwrap_or(after.len());
                &after[end..]
            }
        };
        rest = after.trim_start();
    }
    let word = rest
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    match word.as_str() {
        "primary" => ClusteredItemKind::PrimaryKey,
        "foreign" => ClusteredItemKind::ForeignKey,
        "unique" | "key" | "index" | "fulltext" | "spatial" => ClusteredItemKind::SecondaryIndex,
        _ => ClusteredItemKind::Column,
    }
}

fn strip_word_prefix<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let trimmed = text.trim_start();
    let head = trimmed.get(..word.len())?;
    if !head.eq_ignore_ascii_case(word) {
        return None;
    }
    let rest = &trimmed[word.len()..];
    if rest
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    Some(rest)
}

fn contains_word(text: &str, word: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|part| part.eq_ignore_ascii_case(word))
}

fn validate_clustered_in_table_body(
    sql: &str,
    lower: &str,
    bytes: &[u8],
    open: usize,
    close: usize,
) -> Result<()> {
    let clustered_keyword = |word: &str| word == "clustered" || word == "nonclustered";
    let mut i = open + 1;
    let mut depth = 0i32;
    let mut item_start = i;
    while i < close {
        match bytes[i] {
            b'\'' | b'"' | b'`' => {
                let q = bytes[i];
                i += 1;
                while i < close {
                    if bytes[i] == q {
                        if bytes.get(i + 1) == Some(&q) {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < close && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(close);
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < close && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                i += 1;
            }
            b',' if depth == 0 => {
                i += 1;
                item_start = i;
            }
            b if b.is_ascii_alphabetic() || b == b'_' => {
                let start = i;
                while i < close && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                if depth != 0 {
                    continue;
                }
                let word = &lower[start..i];
                let item = &lower[item_start..start];
                if clustered_keyword(word) {
                    match clustered_item_kind(item) {
                        ClusteredItemKind::PrimaryKey => {}
                        ClusteredItemKind::SecondaryIndex => {
                            return Err(Error::new(
                                ERR_UNSUPPORTED_DDL_OPERATION,
                                "CLUSTERED/NONCLUSTERED keyword is only supported for primary key",
                            ));
                        }
                        ClusteredItemKind::ForeignKey => {
                            return Err(tidb_syntax_error_at(sql, start));
                        }
                        ClusteredItemKind::Column => {
                            // Inline `PRIMARY KEY`, or MySQL's `KEY` synonym
                            // for it; `UNIQUE [KEY]` is a secondary index and
                            // never takes the suffix.
                            let inline_primary = contains_word(item, "primary")
                                || (contains_word(item, "key") && !contains_word(item, "unique"));
                            if !inline_primary {
                                return Err(tidb_syntax_error_at(sql, start));
                            }
                        }
                    }
                } else if word == "reference"
                    && clustered_item_kind(item) == ClusteredItemKind::ForeignKey
                {
                    // TiDB's grammar requires `REFERENCES`; the singular form
                    // fails at this token before the trailing options.
                    return Err(tidb_syntax_error_at(sql, start));
                }
            }
            _ => i += 1,
        }
    }
    Ok(())
}

/// Drops TiDB `CREATE TABLE` extension clauses sqlparser rejects:
/// `PRIMARY KEY (c) CLUSTERED|NONCLUSTERED`, `INDEX (c) GLOBAL` index
/// options, and `pre_split_regions=N` / `shard_row_id_bits=N` table options.
fn strip_tidb_create_table_options(sql: &str, ctx: &ParseContext) -> Result<String> {
    let lower = sql.to_ascii_lowercase();
    let start = [
        "create table",
        "create temporary table",
        "create global temporary table",
    ]
    .iter()
    .filter_map(|needle| lower.find(needle))
    .min()
    .or_else(|| lower.find("alter table"))
    .or_else(|| lower.find("create index"))
    .or_else(|| lower.find("create unique index"));
    let Some(start) = start else {
        return Ok(sql.to_string());
    };
    const GLOBAL: [&str; 2] = ["nonclustered", "clustered"];
    const OPTIONS: [&str; 4] = [
        "pre_split_regions",
        "shard_row_id_bits",
        "auto_id_cache",
        "auto_random_base",
    ];

    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    // Copy everything before the first CREATE TABLE verbatim.
    while i < bytes.len() && i < start {
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    let mut in_sq = false;
    let mut in_dq = false;
    let mut in_bt = false;
    // Partial-index predicates only exist inside a `CREATE TABLE ( … )` body.
    let head = lower[start..].trim_start();
    let partial_ok = head.starts_with("create table")
        || head.starts_with("create temporary table")
        || head.starts_with("create global temporary table");
    // TiDB only accepts `PRE_SPLIT_REGIONS` in CREATE TABLE; ALTER TABLE
    // reports the whole statement as unsupported (8200).
    let alter_ok = head.starts_with("alter table");
    let mut depth = 0i32;
    let mut item_start: Option<usize> = None;
    // Out-buffer offset where the current top-level ALTER TABLE item starts.
    let mut alter_item_start = alter_ok.then_some(out.len());
    while i < bytes.len() {
        let c = bytes[i];
        if in_sq || in_dq || in_bt {
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            match (in_sq, in_dq, in_bt, c) {
                (true, _, _, b'\'') => in_sq = false,
                (_, true, _, b'"') => in_dq = false,
                (_, _, true, b'`') => in_bt = false,
                _ => {}
            }
            continue;
        }
        match c {
            b'(' => {
                if partial_ok && depth == 0 {
                    item_start = Some(i + 1);
                }
                depth += 1;
                out.push('(');
                i += 1;
            }
            b')' => {
                if depth == 1 {
                    item_start = None;
                }
                depth = (depth - 1).max(0);
                out.push(')');
                i += 1;
            }
            b',' if depth == 1 && item_start.is_some() => {
                item_start = Some(i + 1);
                out.push(',');
                i += 1;
            }
            b',' if depth == 0 && alter_item_start.is_some() => {
                out.push(',');
                i += 1;
                alter_item_start = Some(out.len());
            }
            b'\'' => {
                in_sq = true;
                out.push('\'');
                i += 1;
            }
            b'"' => {
                in_dq = true;
                out.push('"');
                i += 1;
            }
            b'`' => {
                in_bt = true;
                out.push('`');
                i += 1;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                // Keep block comments (`/*T![...] ...*/`) verbatim.
                out.push('/');
                out.push('*');
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    let ch = sql[i..].chars().next().unwrap();
                    out.push(ch);
                    i += ch.len_utf8();
                }
                if i + 1 < bytes.len() {
                    out.push('*');
                    out.push('/');
                    i += 2;
                }
            }
            b'-' if i + 1 < bytes.len() && bytes[i + 1] == b'-' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    let ch = sql[i..].chars().next().unwrap();
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    let ch = sql[i..].chars().next().unwrap();
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
            _ if c.is_ascii_alphanumeric() || c == b'_' => {
                let word_start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let word = lower[word_start..i].to_string();
                // TiDB partial index on `ALTER TABLE … ADD INDEX (c) WHERE …`:
                // sqlparser has no predicate on an added index either, so
                // record it and drop the predicate up to the next item.
                if word == "where"
                    && alter_ok
                    && depth == 0
                    && out.trim_end().ends_with(')')
                    && let Some(start) = alter_item_start
                {
                    let end = scan_partial_predicate_end(sql, i);
                    let predicate = sql[i..end].trim();
                    if !predicate.is_empty()
                        && let Some(name) = partial_index_name(&out[start..])
                    {
                        ctx.pending_partial_index_predicates
                            .borrow_mut()
                            .push((name, predicate.to_string()));
                    }
                    while out.ends_with(|ch: char| ch.is_whitespace()) {
                        out.pop();
                    }
                    i = end;
                    continue;
                }
                // TiDB partial index: `UNIQUE KEY idx (c) WHERE <predicate>`.
                // sqlparser has no predicate on an index, so record it and drop
                // the predicate up to the item separator (`WHERE` inside a
                // generated-column/default expression never follows a `)` at
                // table-body depth).
                if word == "where"
                    && partial_ok
                    && depth == 1
                    && out.trim_end().ends_with(')')
                    && let Some(start) = item_start
                {
                    let end = scan_partial_predicate_end(sql, i);
                    let predicate = sql[i..end].trim();
                    if !predicate.is_empty() {
                        let item = &sql[start..word_start];
                        if let Some(name) = partial_index_name(item) {
                            ctx.pending_partial_index_predicates
                                .borrow_mut()
                                .push((name, predicate.to_string()));
                        }
                    }
                    while out.ends_with(|ch: char| ch.is_whitespace()) {
                        out.pop();
                    }
                    i = end;
                    continue;
                }
                if GLOBAL.contains(&word.as_str()) {
                    out.push(' ');
                    continue;
                }
                // `UNIQUE KEY uk (c) /*!80000 INVISIBLE */` — MySQL index
                // visibility. sqlparser has no VISIBLE option, so the flag
                // rides along as a COMMENT marker recovered in
                // `index_def_invisible`; `VISIBLE` is the default and drops.
                if word == "invisible" {
                    out.push_str(" COMMENT '");
                    out.push_str(INVISIBLE_INDEX_MARKER);
                    out.push('\'');
                    continue;
                }
                if word == "visible" {
                    out.push(' ');
                    continue;
                }
                // `UNIQUE INDEX idx(id) GLOBAL` — partition-independent index.
                // sqlparser has no GLOBAL index option, so pass it through as an
                // index COMMENT marker recovered in `index_def_global`. A
                // column-level `KEY GLOBAL` carries the same option on the
                // column's implicit PRIMARY KEY constraint.
                if word == "global"
                    && (out.trim_end().ends_with(')')
                        || out.trim_end().to_ascii_lowercase().ends_with("key"))
                {
                    out.push_str(" COMMENT '");
                    out.push_str(GLOBAL_INDEX_MARKER);
                    out.push('\'');
                    continue;
                }
                // TiDB `UNIQUE KEY idx (b) LOCAL`: the explicit local form is
                // the default, so it only needs to be dropped from the text.
                if word == "local" && out.trim_end().ends_with(')') {
                    out.push(' ');
                    continue;
                }
                // `AUTO_ID_CACHE` / `SHARD_ROW_ID_BITS` / `AUTO_RANDOM_BASE` on
                // ALTER TABLE stay in the text: the generic option parser
                // (`parse_alter_table_options`) reads them.
                let keep_for_alter = !partial_ok
                    && matches!(
                        word.as_str(),
                        "auto_id_cache" | "shard_row_id_bits" | "auto_random_base"
                    );
                if OPTIONS.contains(&word.as_str()) && !keep_for_alter {
                    // `name [=] digits` table option (TiDB accepts both).
                    let mut j = i;
                    while j < bytes.len() && (bytes[j] as char).is_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len() && bytes[j] == b'=' {
                        j += 1;
                        while j < bytes.len() && (bytes[j] as char).is_whitespace() {
                            j += 1;
                        }
                    }
                    {
                        let num_start = j;
                        while j < bytes.len() && bytes[j].is_ascii_digit() {
                            j += 1;
                        }
                        if j > num_start {
                            // `AUTO_ID_CACHE` keeps its digits: values past
                            // i64 are rejected by the DDL layer with 1105.
                            // Only CREATE TABLE strips it here; ALTER TABLE
                            // keeps the option for `parse_alter_table_options`.
                            if word == "auto_id_cache" && partial_ok {
                                let raw = String::from_utf8_lossy(&bytes[num_start..j]).to_string();
                                *ctx.pending_auto_id_cache.borrow_mut() = Some(raw);
                                out.push(' ');
                                i = j;
                                continue;
                            }
                            if word == "auto_random_base" && partial_ok {
                                let raw = String::from_utf8_lossy(&bytes[num_start..j]);
                                let value = raw.parse::<i64>().unwrap_or(0);
                                ctx.pending_auto_random_base.set(Some(value));
                                out.push(' ');
                                i = j;
                                continue;
                            }
                            let value: u32 = String::from_utf8_lossy(&bytes[num_start..j])
                                .parse()
                                .unwrap_or(0);
                            match word.as_str() {
                                "shard_row_id_bits" => {
                                    ctx.pending_shard_row_id_bits.set(Some(value));
                                }
                                "pre_split_regions" => {
                                    if alter_ok {
                                        return Err(Error::new(
                                            ERR_UNSUPPORTED_DDL_OPERATION,
                                            "This type of ALTER TABLE is currently unsupported",
                                        ));
                                    }
                                    ctx.pending_pre_split_regions.set(Some(value));
                                }
                                _ => {}
                            }
                            out.push(' ');
                            i = j;
                            continue;
                        }
                    }
                }
                out.push_str(&sql[word_start..i]);
            }
            _ => {
                let ch = sql[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    Ok(out)
}

/// End of a partial-index predicate: the next `,` or `)` at the table-body
/// depth, skipping strings, backticks, and nested parentheses.
fn scan_partial_predicate_end(sql: &str, from: usize) -> usize {
    let bytes = sql.as_bytes();
    let mut i = from;
    let mut depth = 0i32;
    let mut in_sq = false;
    let mut in_dq = false;
    let mut in_bt = false;
    while i < bytes.len() {
        let c = bytes[i];
        if in_sq {
            if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if c == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_sq = false;
            }
            i += 1;
            continue;
        }
        if in_dq || in_bt {
            if (in_dq && c == b'"') || (in_bt && c == b'`') {
                in_dq = false;
                in_bt = false;
            }
            i += 1;
            continue;
        }
        match c {
            b'\'' => in_sq = true,
            b'"' => in_dq = true,
            b'`' => in_bt = true,
            b'(' => depth += 1,
            b')' => {
                if depth == 0 {
                    return i;
                }
                depth -= 1;
            }
            b',' if depth == 0 => return i,
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

/// Name of the index a table-item text defines, for partial-index bookkeeping:
/// `unique key testidx (c)` → `testidx`, `key (c)` → `c`, `primary key (c)` →
/// `PRIMARY`. `None` when the item is not an index definition.
fn partial_index_name(item: &str) -> Option<String> {
    let bytes = item.as_bytes();
    let mut tokens: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'`' {
            let start = i + 1;
            i += 1;
            while i < bytes.len() && bytes[i] != b'`' {
                i += 1;
            }
            tokens.push((start, i));
            i += 1;
        } else if c.is_ascii_alphanumeric() || c == b'_' || c == b'$' {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
            tokens.push((start, i));
        } else if c == b'(' || c == b')' || c == b',' {
            tokens.push((i, i + 1));
            i += 1;
        } else {
            i += 1;
        }
    }
    let text = |t: (usize, usize)| &item[t.0..t.1];
    // Find the first `KEY` / `INDEX` keyword (a column may legitimately be
    // named `key`, but an index definition is the only place followed by a
    // column list or a name + column list).
    let mut keyword = None;
    for (n, token) in tokens.iter().enumerate() {
        let word = text(*token);
        if word.eq_ignore_ascii_case("key") || word.eq_ignore_ascii_case("index") {
            keyword = Some(n);
            break;
        }
    }
    let keyword = keyword?;
    if keyword > 0 && text(tokens[keyword - 1]).eq_ignore_ascii_case("primary") {
        return Some("PRIMARY".to_string());
    }
    let open = tokens[keyword + 1..].iter().position(|t| text(*t) == "(")?;
    // `KEY idx (c)` vs `KEY (c)`: anything between the keyword and `(` is the
    // explicit name.
    if open > 0 {
        let name_token = tokens[keyword + 1];
        return Some(text(name_token).to_string());
    }
    // Unnamed index takes its first column name; an expression part is
    // `expression_index`.
    let first = tokens.get(keyword + 1 + open + 1)?;
    let name = text(*first);
    if name == "(" {
        Some("expression_index".to_string())
    } else {
        Some(name.to_string())
    }
}

/// Skips `!=`, strings, backticks, and MySQL version comments `/*! ... */`.
fn rewrite_mysql_bang(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len() + 16);
    let bytes = sql.as_bytes();
    let mut i = 0;
    let mut in_sq = false;
    let mut in_dq = false;
    let mut in_bt = false;
    while i < bytes.len() {
        let c = bytes[i];
        if in_sq {
            if c == b'\'' {
                out.push('\'');
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    out.push('\'');
                    i += 2;
                    continue;
                }
                in_sq = false;
                i += 1;
                continue;
            }
            if c == b'\\' && i + 1 < bytes.len() {
                out.push('\\');
                let ch = sql[i + 1..].chars().next().unwrap();
                out.push(ch);
                i += 1 + ch.len_utf8();
                continue;
            }
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if in_dq {
            if c == b'"' {
                out.push('"');
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    out.push('"');
                    i += 2;
                    continue;
                }
                in_dq = false;
                i += 1;
                continue;
            }
            if c == b'\\' && i + 1 < bytes.len() {
                out.push('\\');
                let ch = sql[i + 1..].chars().next().unwrap();
                out.push(ch);
                i += 1 + ch.len_utf8();
                continue;
            }
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if in_bt {
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            if c == b'`' {
                in_bt = false;
            }
            i += ch.len_utf8();
            continue;
        }
        match c {
            b'\'' => {
                in_sq = true;
                out.push('\'');
                i += 1;
            }
            b'"' => {
                in_dq = true;
                out.push('"');
                i += 1;
            }
            b'`' => {
                in_bt = true;
                out.push('`');
                i += 1;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                // Keep `/*! ... */` / `/* ... */` verbatim (version comments use `!`).
                out.push('/');
                out.push('*');
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    let ch = sql[i..].chars().next().unwrap();
                    out.push(ch);
                    i += ch.len_utf8();
                }
                if i + 1 < bytes.len() {
                    out.push('*');
                    out.push('/');
                    i += 2;
                }
            }
            b'-' if i + 1 < bytes.len() && bytes[i + 1] == b'-' => {
                out.push('-');
                out.push('-');
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    let ch = sql[i..].chars().next().unwrap();
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
            b'#' => {
                out.push('#');
                i += 1;
                while i < bytes.len() && bytes[i] != b'\n' {
                    let ch = sql[i..].chars().next().unwrap();
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
            b'!' => {
                let next = skip_ws(bytes, i + 1);
                if next < bytes.len() && bytes[next] == b'(' {
                    // `!(...)` / `! (...)` → `__sealdb_bang(...)`
                    out.push_str(internal::BANG);
                    out.push_str(&sql[i + 1..next]);
                    out.push('(');
                    i = next + 1;
                } else if next < bytes.len() && bytes[next] == b'=' {
                    // `!=`
                    out.push('!');
                    i += 1;
                } else {
                    // Bare `! expr` without paren: map to keyword NOT (opcode.Not).
                    out.push_str(" NOT ");
                    i += 1;
                }
            }
            _ => {
                let ch = sql[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

/// MySQL `WEIGHT_STRING(expr AS CHAR(n))` / `AS BINARY(n)`: sqlparser has no
/// `AS` clause inside a function call, so rewrite it to extra arguments
/// (`WEIGHT_STRING(expr, 'CHAR', n)`) that `lower` keeps as a normal call.
fn rewrite_weight_string_padding(sql: &str) -> String {
    let lower = sql.to_ascii_lowercase();
    if !lower.contains("weight_string") {
        return sql.to_string();
    }
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 16);
    let mut i = 0;
    while i < bytes.len() {
        let keyword = lower[i..].starts_with("weight_string")
            && (i == 0 || !is_ident_char(bytes[i - 1]))
            && !is_ident_char(bytes.get(i + 13).copied().unwrap_or(b' '));
        if keyword {
            let mut open = i + "weight_string".len();
            while open < bytes.len() && bytes[open].is_ascii_whitespace() {
                open += 1;
            }
            if bytes.get(open) == Some(&b'(') {
                let close = skip_balanced(bytes, open);
                if close > open + 1 && close <= bytes.len() && bytes[close - 1] == b')' {
                    let inner = &sql[open + 1..close - 1];
                    if let Some(rewritten) = weight_string_padding_args(inner) {
                        out.push_str("weight_string(");
                        out.push_str(&rewritten);
                        out.push(')');
                        i = close;
                        continue;
                    }
                }
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Split `expr AS CHAR(n)` / `expr AS BINARY(n)` into
/// `expr, 'CHAR', n`. Only a top-level `AS` (outside quotes and nested
/// parentheses) counts, so `CAST(x AS DATE)` stays inside `expr`.
fn weight_string_padding_args(inner: &str) -> Option<String> {
    let bytes = inner.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = 0;
    let mut as_at = None;
    while i < bytes.len() {
        if let Some(q) = quote {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match bytes[i] {
            b'\'' | b'"' | b'`' => quote = Some(bytes[i]),
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {
                if depth == 0
                    && (bytes[i] == b'a' || bytes[i] == b'A')
                    && i + 1 < bytes.len()
                    && (bytes[i + 1] == b's' || bytes[i + 1] == b'S')
                    && i > 0
                    && bytes[i - 1].is_ascii_whitespace()
                    && bytes.get(i + 2).is_some_and(|b| b.is_ascii_whitespace())
                {
                    as_at = Some(i);
                }
            }
        }
        i += 1;
    }
    let as_at = as_at?;
    let expr = inner[..as_at].trim();
    let tail = inner[as_at + 2..].trim();
    let (kind, rest) = {
        let low = tail.to_ascii_lowercase();
        if let Some(rest) = low.strip_prefix("char") {
            ("CHAR", &tail[tail.len() - rest.len()..])
        } else {
            let rest = low.strip_prefix("binary")?;
            ("BINARY", &tail[tail.len() - rest.len()..])
        }
    };
    let rest = rest.trim();
    let length = rest.strip_prefix('(')?.strip_suffix(')')?.trim();
    if expr.is_empty() || length.is_empty() {
        return None;
    }
    Some(format!("{expr}, '{kind}', {length}"))
}

/// Composite MySQL interval units (`SECOND_MICROSECOND`, `DAY_SECOND`, …) are
/// absent from sqlparser's grammar. Rewrite
/// `INTERVAL <value> HOUR_MINUTE` as
/// `INTERVAL __sealdb_interval_composite(<value>, 'HOUR_MINUTE') MICROSECOND`
/// so the statement parses; `lower_interval_parts` recovers the real unit.
fn rewrite_mysql_interval_minute_second(sql: &str) -> String {
    let lower = sql.to_ascii_lowercase();
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        if let Some(q) = quote {
            let b = bytes[i];
            // Copy whole UTF-8 scalars so non-ASCII literals survive verbatim.
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            if b == b'\\' && i < bytes.len() {
                let ch = sql[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            } else if b == q {
                quote = None;
            }
            continue;
        }
        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            quote = Some(bytes[i]);
            out.push(bytes[i] as char);
            i += 1;
            continue;
        }
        let at_word_start = i == 0 || !is_word_byte(bytes[i - 1]);
        if at_word_start && lower[i..].starts_with("interval") && word_boundary_at(bytes, i + 8) {
            out.push_str(&sql[i..i + 8]);
            i += 8;
            if let Some((unit, unit_start)) = find_composite_interval_unit(&lower, bytes, i) {
                let value_start = skip_ws_and_comments(bytes, i);
                out.push_str(&sql[i..value_start]);
                let value = sql[value_start..unit_start].trim();
                out.push_str("__sealdb_interval_composite(");
                out.push_str(value);
                out.push_str(", '");
                out.push_str(&unit.to_ascii_uppercase());
                out.push_str("') MICROSECOND");
                i = unit_start + unit.len();
            }
            continue;
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// MySQL composite interval units, longest first so prefixes cannot win.
const COMPOSITE_INTERVAL_UNITS: [&str; 11] = [
    "second_microsecond",
    "minute_microsecond",
    "hour_microsecond",
    "day_microsecond",
    "minute_second",
    "hour_second",
    "hour_minute",
    "day_second",
    "day_minute",
    "year_month",
    "day_hour",
];

/// `EXTRACT(<composite unit> FROM <expr>)` → `extract('<unit>', <expr>)`.
///
/// sqlparser's `DateTimeField` only knows the single-field units, so the
/// composite ones (`DAY_HOUR`, `DAY_MICROSECOND`, …) must be spelled as a
/// function call before parsing. The `extract` builtin keeps the unit as a
/// literal and restores as `extract(<unit> from <expr>)`.
fn rewrite_extract_composite_units(sql: &str) -> String {
    let lower = sql.to_ascii_lowercase();
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        if let Some(q) = quote {
            let b = bytes[i];
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            if b == b'\\' && i < bytes.len() {
                let ch = sql[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            } else if b == q {
                quote = None;
            }
            continue;
        }
        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            quote = Some(bytes[i]);
            out.push(bytes[i] as char);
            i += 1;
            continue;
        }
        let at_word_start = i == 0 || !is_word_byte(bytes[i - 1]);
        if at_word_start && lower[i..].starts_with("extract") && word_boundary_at(bytes, i + 7) {
            let open = skip_ws_and_comments(bytes, i + 7);
            if open < bytes.len() && bytes[open] == b'(' {
                if let Some((unit, inner_start, close)) =
                    composite_extract_unit(&lower, bytes, open + 1)
                {
                    out.push_str(&sql[i..open + 1]);
                    out.push('\'');
                    out.push_str(unit);
                    out.push_str("', ");
                    out.push_str(&sql[inner_start..close]);
                    out.push(')');
                    i = close + 1;
                    continue;
                }
                // Leave a single-field `EXTRACT(...)` for sqlparser.
                out.push_str(&sql[i..open + 1]);
                i = open + 1;
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Recognise `<composite unit> FROM <expr>)` starting just inside an
/// `EXTRACT(`. Returns the unit, the offset of the value expression and the
/// offset of the closing paren.
fn composite_extract_unit(
    lower: &str,
    bytes: &[u8],
    start: usize,
) -> Option<(&'static str, usize, usize)> {
    let unit_start = skip_ws_and_comments(bytes, start);
    if unit_start >= bytes.len()
        || !(bytes[unit_start].is_ascii_alphabetic() || bytes[unit_start] == b'_')
    {
        return None;
    }
    let mut unit_end = unit_start;
    while unit_end < bytes.len() && is_word_byte(bytes[unit_end]) {
        unit_end += 1;
    }
    let unit = COMPOSITE_INTERVAL_UNITS
        .iter()
        .find(|candidate| lower[unit_start..unit_end].eq_ignore_ascii_case(candidate))?;
    let from_start = skip_ws_and_comments(bytes, unit_end);
    if from_start + 4 > bytes.len() || !lower[from_start..].starts_with("from") {
        return None;
    }
    if !word_boundary_at(bytes, from_start + 4) {
        return None;
    }
    let value_start = skip_ws_and_comments(bytes, from_start + 4);
    let mut i = value_start;
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' | b'`' => quote = Some(b),
            b'(' => depth += 1,
            b')' if depth == 0 => return Some((unit, value_start, i)),
            b')' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    None
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn word_boundary_at(bytes: &[u8], at: usize) -> bool {
    at >= bytes.len() || !is_word_byte(bytes[at])
}

/// Find a composite interval unit that terminates an `INTERVAL <value>`.
fn find_composite_interval_unit(
    lower: &str,
    bytes: &[u8],
    start: usize,
) -> Option<(&'static str, usize)> {
    let mut i = start;
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' | b'`' => {
                quote = Some(b);
                i += 1;
                continue;
            }
            b'(' => {
                depth += 1;
                i += 1;
                continue;
            }
            b')' => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
                i += 1;
                continue;
            }
            b',' if depth == 0 => return None,
            _ => {}
        }
        if depth == 0 && b.is_ascii_alphabetic() {
            for unit in COMPOSITE_INTERVAL_UNITS {
                if lower[i..].starts_with(unit) && word_boundary_at(bytes, i + unit.len()) {
                    return Some((unit, i));
                }
            }
        }
        i += 1;
    }
    None
}

/// Unwrap `((SELECT …) UNION [ALL] (SELECT …))` → `(SELECT … UNION [ALL] SELECT …)`
/// so sqlparser accepts the derived table (TiDB/MySQL allow the parenthesized form).
fn rewrite_mysql_union_derived_parens(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    let mut in_sq = false;
    let mut in_dq = false;
    let mut in_bt = false;
    while i < bytes.len() {
        let c = bytes[i];
        if in_sq || in_dq || in_bt {
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            if in_sq && c == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    out.push('\'');
                    i += 2;
                    continue;
                }
                in_sq = false;
            } else if in_dq && c == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    out.push('"');
                    i += 2;
                    continue;
                }
                in_dq = false;
            } else if in_bt && c == b'`' {
                in_bt = false;
            } else if (in_sq || in_dq) && c == b'\\' && i + 1 < bytes.len() {
                let esc = sql[i + 1..].chars().next().unwrap();
                out.push(esc);
                i += 1 + esc.len_utf8();
                continue;
            }
            i += ch.len_utf8();
            continue;
        }
        match c {
            b'\'' => {
                in_sq = true;
                out.push('\'');
                i += 1;
                continue;
            }
            b'"' => {
                in_dq = true;
                out.push('"');
                i += 1;
                continue;
            }
            b'`' => {
                in_bt = true;
                out.push('`');
                i += 1;
                continue;
            }
            b'(' => {
                if let Some((rewritten, end)) = try_unwrap_union_derived(sql, bytes, i) {
                    out.push_str(&rewritten);
                    i = end;
                    continue;
                }
            }
            _ => {}
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// If `sql[start..]` is `((SELECT…) UNION… (SELECT…))`, return unwrapped form + end idx.
fn try_unwrap_union_derived(sql: &str, bytes: &[u8], start: usize) -> Option<(String, usize)> {
    if bytes.get(start) != Some(&b'(') {
        return None;
    }
    let close = skip_balanced(bytes, start);
    if close <= start + 1 {
        return None;
    }
    let inner = sql[start + 1..close - 1].trim();
    let ib = inner.as_bytes();
    let mut pos = skip_ws_and_comments(ib, 0);
    // Require leading `(SELECT…)`
    if pos >= ib.len() || ib[pos] != b'(' {
        return None;
    }
    let arm1_close = skip_balanced(ib, pos);
    if arm1_close <= pos + 1 {
        return None;
    }
    let arm1 = inner[pos + 1..arm1_close - 1].trim();
    if !keyword_at(
        arm1.as_bytes(),
        skip_ws_and_comments(arm1.as_bytes(), 0),
        "SELECT",
    ) {
        return None;
    }
    pos = skip_ws_and_comments(ib, arm1_close);
    if !keyword_at(ib, pos, "UNION") {
        return None;
    }
    let union_kw_end = pos + 5;
    let after_union = skip_ws_and_comments(ib, union_kw_end);
    let (all_kw, after_all) = if keyword_at(ib, after_union, "ALL") {
        (true, skip_ws_and_comments(ib, after_union + 3))
    } else if keyword_at(ib, after_union, "DISTINCT") {
        (false, skip_ws_and_comments(ib, after_union + 8))
    } else {
        (false, after_union)
    };
    if after_all >= ib.len() || ib[after_all] != b'(' {
        return None;
    }
    let arm2_close = skip_balanced(ib, after_all);
    if arm2_close <= after_all + 1 {
        return None;
    }
    let arm2 = inner[after_all + 1..arm2_close - 1].trim();
    if !keyword_at(
        arm2.as_bytes(),
        skip_ws_and_comments(arm2.as_bytes(), 0),
        "SELECT",
    ) {
        return None;
    }
    // Only rewrite when the rest of the inner is trailing whitespace (binary UNION).
    let rest = skip_ws_and_comments(ib, arm2_close);
    if rest < ib.len() {
        return None;
    }
    let mut rewritten = String::from("(");
    rewritten.push_str(arm1);
    rewritten.push_str(if all_kw { " union all " } else { " union " });
    rewritten.push_str(arm2);
    rewritten.push(')');
    Some((rewritten, close))
}

/// TiDB `FROM t AS OF TIMESTAMP <expr>` (stale read). sqlparser's MySQL
/// grammar has no clause in that order, so rewrite it to sqlparser's native
/// table-version form `FROM t TIMESTAMP AS OF <expr>`; lowering reads the
/// `TableVersion::TimestampAsOf` node directly into `TableName::as_of_ts`
/// without a marker alias. `ctx.pending_as_of_count` records how many clauses
/// this rewrite produced so lowering can reject a user-written version clause.
fn rewrite_as_of_timestamp(sql: &str, ctx: &ParseContext) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    let mut count = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\'' || c == b'"' || c == b'`' {
            let end = scan_quoted_end(bytes, i);
            out.push_str(&sql[i..end]);
            i = end;
            continue;
        }
        if c == b'-' && bytes.get(i + 1) == Some(&b'-')
            || c == b'#'
            || (c == b'/' && bytes.get(i + 1) == Some(&b'*'))
        {
            let end = scan_comment_end(sql, i);
            out.push_str(&sql[i..end]);
            i = end;
            continue;
        }
        if keyword_at(bytes, i, "AS") {
            let of = skip_ws(bytes, i + 2);
            if keyword_at(bytes, of, "OF") {
                let ts = skip_ws(bytes, of + 2);
                if keyword_at(bytes, ts, "TIMESTAMP") {
                    let expr_start = skip_ws(bytes, ts + "TIMESTAMP".len());
                    let expr_end = scan_as_of_expr_end(bytes, expr_start);
                    if expr_end > expr_start {
                        let expr = sql[expr_start..expr_end].trim();
                        out.push_str("TIMESTAMP AS OF ");
                        out.push_str(expr);
                        count += 1;
                        i = expr_end;
                        continue;
                    }
                }
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    ctx.pending_as_of_count.set(count);
    out
}

/// TiDB `NEXT VALUE FOR <sequence>` is a synonym for `nextval(<sequence>)`.
/// sqlparser has no grammar for it, so spell the call out (the argument stays a
/// sequence name; the planner never resolves it as a column).
fn rewrite_next_value_for(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 16);
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\'' || c == b'"' || c == b'`' {
            let end = scan_quoted_end(bytes, i);
            out.push_str(&sql[i..end]);
            i = end;
            continue;
        }
        if c == b'-' && bytes.get(i + 1) == Some(&b'-')
            || c == b'#'
            || (c == b'/' && bytes.get(i + 1) == Some(&b'*'))
        {
            let end = scan_comment_end(sql, i);
            out.push_str(&sql[i..end]);
            i = end;
            continue;
        }
        if keyword_at(bytes, i, "NEXT") {
            let value = skip_ws_and_comments(bytes, i + "NEXT".len());
            if keyword_at(bytes, value, "VALUE") {
                let for_kw = skip_ws_and_comments(bytes, value + "VALUE".len());
                if keyword_at(bytes, for_kw, "FOR") {
                    let name_start = skip_ws_and_comments(bytes, for_kw + "FOR".len());
                    if let Some(name_end) = sequence_ref_end(bytes, name_start) {
                        out.push_str("nextval(");
                        out.push_str(&sql[name_start..name_end]);
                        out.push(')');
                        i = name_end;
                        continue;
                    }
                }
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

/// End (exclusive) of a `name` / `db.name` sequence reference at `start`.
fn sequence_ref_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = ident_part_end(bytes, start)?;
    loop {
        let dot = skip_ws(bytes, i);
        if bytes.get(dot) != Some(&b'.') {
            return Some(i);
        }
        let next = skip_ws(bytes, dot + 1);
        i = ident_part_end(bytes, next)?;
    }
}

/// End (exclusive) of one identifier part (bare or backtick-quoted).
fn ident_part_end(bytes: &[u8], start: usize) -> Option<usize> {
    match bytes.get(start)? {
        b'`' => Some(scan_quoted_end(bytes, start)),
        b if is_ident_byte(*b) => {
            let mut i = start;
            while i < bytes.len() && (is_ident_byte(bytes[i]) || bytes[i] == b'$') {
                i += 1;
            }
            Some(i)
        }
        _ => None,
    }
}

/// End (exclusive) of the quoted token starting at `start`.
fn scan_quoted_end(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && quote != b'`' {
            i += 2;
            continue;
        }
        if b == quote {
            if bytes.get(i + 1) == Some(&quote) {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

/// End (exclusive) of a `--` / `#` / `/* */` comment starting at `start`.
fn scan_comment_end(sql: &str, start: usize) -> usize {
    let bytes = sql.as_bytes();
    if bytes.get(start) == Some(&b'/') {
        return sql[start + 2..]
            .find("*/")
            .map(|p| start + 2 + p + 2)
            .unwrap_or(bytes.len());
    }
    sql[start..]
        .find('\n')
        .map(|p| start + p + 1)
        .unwrap_or(bytes.len())
}

/// Rewrite `expr MEMBER OF (json_expr)` to `json_memberof(cast(expr AS json), json_expr)`
/// so sqlparser can lower it; EXPLAIN prints TiDB's `json_memberof(…)` shape.
fn rewrite_member_of(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\'' || bytes[i] == b'"' || bytes[i] == b'`' {
            let end = scan_quoted_end(bytes, i);
            out.push_str(&sql[i..end]);
            i = end;
            continue;
        }
        if keyword_at(bytes, i, "MEMBER") {
            let of = skip_ws(bytes, i + "MEMBER".len());
            if keyword_at(bytes, of, "OF") {
                let open = skip_ws(bytes, of + "OF".len());
                if bytes.get(open) == Some(&b'(')
                    && let Some(close) = matching_paren(bytes, open)
                {
                    // Walk back over the left operand (skip trailing ws on `out`).
                    let left = {
                        let trimmed = out.trim_end();
                        let cut = trimmed.len();
                        // Drop a wrapping `(` that opened just before MEMBER.
                        let left_expr = if trimmed.ends_with('(') {
                            // Keep the paren on out; left is empty sentinel —
                            // fall through to non-rewrite.
                            String::new()
                        } else {
                            // Find start of left primary: number, ident, quoted
                            // literal, or `)`.
                            let b = trimmed.as_bytes();
                            let mut s = b.len();
                            if s > 0 && b[s - 1] == b')' {
                                // Balanced call / paren expr.
                                let mut depth = 0i32;
                                while s > 0 {
                                    s -= 1;
                                    match b[s] {
                                        b')' => depth += 1,
                                        b'(' => {
                                            depth -= 1;
                                            if depth == 0 {
                                                break;
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                trimmed[s..].to_string()
                            } else if s > 0 && matches!(b[s - 1], b'\'' | b'"' | b'`') {
                                // Quoted literal / identifier: walk back to its
                                // opening quote, honouring backslash escapes.
                                let quote = b[s - 1];
                                s -= 1;
                                while s > 0 {
                                    if b[s - 1] == quote {
                                        let mut escapes = 0;
                                        let mut k = s - 1;
                                        while k > 0 && b[k - 1] == b'\\' {
                                            escapes += 1;
                                            k -= 1;
                                        }
                                        if escapes % 2 == 0 {
                                            s -= 1;
                                            break;
                                        }
                                    }
                                    s -= 1;
                                }
                                trimmed[s..].to_string()
                            } else {
                                while s > 0 && (is_ident_byte(b[s - 1]) || b[s - 1] == b'.') {
                                    s -= 1;
                                }
                                trimmed[s..].to_string()
                            }
                        };
                        (cut, left_expr)
                    };
                    if !left.1.is_empty() {
                        let keep_len = left.0 - left.1.len();
                        out.truncate(keep_len);
                        let rhs = sql[open + 1..close].trim();
                        out.push_str("json_memberof(cast(");
                        out.push_str(&left.1);
                        out.push_str(" as json), ");
                        out.push_str(rhs);
                        out.push(')');
                        i = close + 1;
                        continue;
                    }
                }
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out
}

/// Strip `AS OF TIMESTAMP <expr>` from `SET TRANSACTION …` so sqlparser can
/// parse the remaining READ ONLY / isolation clauses. The session detects the
/// stale-read intent from the original statement text (`contains("as of")`).
fn strip_set_txn_as_of(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let trim_start = sql.len() - sql.trim_start().len();
    let is_set_txn = keyword_at(bytes, trim_start, "SET") && {
        let after = skip_ws(bytes, trim_start + "SET".len());
        let scope_end = if keyword_at(bytes, after, "SESSION") {
            skip_ws(bytes, after + "SESSION".len())
        } else if keyword_at(bytes, after, "GLOBAL") {
            skip_ws(bytes, after + "GLOBAL".len())
        } else {
            after
        };
        keyword_at(bytes, scope_end, "TRANSACTION")
    };
    if !is_set_txn {
        return sql.to_string();
    }
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\'' || bytes[i] == b'"' || bytes[i] == b'`' {
            let end = scan_quoted_end(bytes, i);
            out.push_str(&sql[i..end]);
            i = end;
            continue;
        }
        if keyword_at(bytes, i, "AS") {
            let of = skip_ws(bytes, i + 2);
            if keyword_at(bytes, of, "OF") {
                let ts = skip_ws(bytes, of + 2);
                if keyword_at(bytes, ts, "TIMESTAMP") {
                    let expr_start = skip_ws(bytes, ts + "TIMESTAMP".len());
                    let expr_end = scan_as_of_expr_end(bytes, expr_start);
                    if expr_end > expr_start {
                        i = expr_end;
                        continue;
                    }
                }
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    out.trim_end().to_string()
}

/// TiDB `START TRANSACTION [READ ONLY] AS OF TIMESTAMP <expr>` (stale-read
/// transaction). sqlparser's MySQL dialect has no `AS OF TIMESTAMP` clause, so
/// strip it here and hand the raw operand text back for the session's `BEGIN`
/// handler. The operand is later resolved by `BEGIN`, and a `NULL` operand must
/// fail with TiDB's `ErrAsOf` (8135).
fn extract_begin_as_of(sql: &str) -> (String, Vec<Option<String>>) {
    let bytes = sql.as_bytes();
    let trim_start = sql.len() - sql.trim_start().len();
    let begins_txn = keyword_at(bytes, trim_start, "START") && {
        let after = skip_ws(bytes, trim_start + "START".len());
        keyword_at(bytes, after, "TRANSACTION") || keyword_at(bytes, after, "TRAN")
    } || keyword_at(bytes, trim_start, "BEGIN");
    if !begins_txn {
        return (sql.to_string(), Vec::new());
    }
    let mut out = String::with_capacity(sql.len());
    let mut found: Vec<Option<String>> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\'' || bytes[i] == b'"' || bytes[i] == b'`' {
            let end = scan_quoted_end(bytes, i);
            out.push_str(&sql[i..end]);
            i = end;
            continue;
        }
        if bytes[i] == b'-' && bytes.get(i + 1) == Some(&b'-') || bytes[i] == b'#' {
            let end = scan_comment_end(sql, i);
            out.push_str(&sql[i..end]);
            i = end;
            continue;
        }
        if keyword_at(bytes, i, "AS") {
            let of = skip_ws(bytes, i + 2);
            if keyword_at(bytes, of, "OF") {
                let ts = skip_ws(bytes, of + 2);
                if keyword_at(bytes, ts, "TIMESTAMP") {
                    let expr_start = skip_ws(bytes, ts + "TIMESTAMP".len());
                    let expr_end = scan_as_of_expr_end(bytes, expr_start);
                    if expr_end > expr_start {
                        found.push(Some(sql[expr_start..expr_end].trim().to_string()));
                        i = expr_end;
                        continue;
                    }
                }
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    (out.trim_end().to_string(), found)
}

/// End (exclusive) of the `AS OF TIMESTAMP` operand. Accepts the shapes TiDB
/// allows in practice: user/system variables, quoted literals, function
/// calls, bracketed expressions, plain identifiers/numbers, and arithmetic
/// with `INTERVAL` (`NOW(6) - INTERVAL 0.05 SECOND`).
fn scan_as_of_expr_end(bytes: &[u8], start: usize) -> usize {
    let mut i = scan_as_of_primary(bytes, start);
    loop {
        let after = skip_ws(bytes, i);
        let op = match bytes.get(after).copied() {
            Some(b'+') | Some(b'-') => after,
            _ => break,
        };
        // Do not treat `--` comment as arithmetic.
        if bytes[op] == b'-' && bytes.get(op + 1) == Some(&b'-') {
            break;
        }
        let rhs = skip_ws(bytes, op + 1);
        if rhs >= bytes.len() {
            break;
        }
        // `INTERVAL <n> <unit>` or another primary (`@a`, `now()`, …).
        if keyword_at(bytes, rhs, "INTERVAL") {
            let mut j = skip_ws(bytes, rhs + "INTERVAL".len());
            j = scan_as_of_primary(bytes, j);
            j = skip_ws(bytes, j);
            // unit identifier (`SECOND`, `DAY`, …)
            while j < bytes.len() && is_ident_byte(bytes[j]) {
                j += 1;
            }
            i = j;
            continue;
        }
        let next = scan_as_of_primary(bytes, rhs);
        if next <= rhs {
            break;
        }
        i = next;
    }
    i
}

/// One primary operand of an `AS OF TIMESTAMP` expression.
fn scan_as_of_primary(bytes: &[u8], start: usize) -> usize {
    let mut i = skip_ws(bytes, start);
    if i >= bytes.len() {
        return i;
    }
    match bytes[i] {
        b'\'' | b'"' | b'`' => return scan_quoted_end(bytes, i),
        b'(' => {
            return matching_paren(bytes, i)
                .map(|p| p + 1)
                .unwrap_or(bytes.len());
        }
        _ => {}
    }
    while i < bytes.len() {
        let b = bytes[i];
        if is_ident_byte(b) || b == b'@' || b == b'.' || b == b'$' || b == b':' {
            i += 1;
        } else {
            break;
        }
    }
    let after = skip_ws(bytes, i);
    if bytes.get(after) == Some(&b'(')
        && let Some(close) = matching_paren(bytes, after)
    {
        return close + 1;
    }
    i
}

/// Strip MySQL parenthesized table refs that are not subqueries.
/// `FROM (t)`, `FROM (t a, t2 b)`, `FROM (t JOIN t2)` → unwrapped for sqlparser.
fn rewrite_mysql_paren_from(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    let mut in_sq = false;
    let mut in_dq = false;
    let mut in_bt = false;
    while i < bytes.len() {
        let c = bytes[i];
        if in_sq {
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            if c == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    out.push('\'');
                    i += 2;
                    continue;
                }
                in_sq = false;
            } else if c == b'\\' && i + 1 < bytes.len() {
                let esc = sql[i + 1..].chars().next().unwrap();
                out.push(esc);
                i += 1 + esc.len_utf8();
                continue;
            }
            i += ch.len_utf8();
            continue;
        }
        if in_dq {
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            if c == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    out.push('"');
                    i += 2;
                    continue;
                }
                in_dq = false;
            } else if c == b'\\' && i + 1 < bytes.len() {
                let esc = sql[i + 1..].chars().next().unwrap();
                out.push(esc);
                i += 1 + esc.len_utf8();
                continue;
            }
            i += ch.len_utf8();
            continue;
        }
        if in_bt {
            let ch = sql[i..].chars().next().unwrap();
            out.push(ch);
            if c == b'`' {
                in_bt = false;
            }
            i += ch.len_utf8();
            continue;
        }
        if c == b'\'' {
            in_sq = true;
            out.push('\'');
            i += 1;
            continue;
        }
        if c == b'"' {
            in_dq = true;
            out.push('"');
            i += 1;
            continue;
        }
        if c == b'`' {
            in_bt = true;
            out.push('`');
            i += 1;
            continue;
        }
        if keyword_at(bytes, i, "FROM") {
            out.push_str(&sql[i..i + 4]);
            i += 4;
            // Unwrap one or more `(table-ref)` groups after FROM (not subqueries).
            loop {
                let after = skip_ws_and_comments(bytes, i);
                if after >= bytes.len() || bytes[after] != b'(' {
                    break;
                }
                let close = skip_balanced(bytes, after);
                if close <= after + 1 {
                    break;
                }
                let inner = sql[after + 1..close - 1].trim();
                let inner_bytes = inner.as_bytes();
                let start = skip_ws_and_comments(inner_bytes, 0);
                // Derived table / subquery — leave parentheses alone.
                if keyword_at(inner_bytes, start, "SELECT")
                    || keyword_at(inner_bytes, start, "WITH")
                    || keyword_at(inner_bytes, start, "VALUES")
                    || keyword_at(inner_bytes, start, "TABLE")
                {
                    break;
                }
                // A parenthesized join expression keeps its grouping: the
                // alias/join operands inside (`(t1 AS ref_0 JOIN …)`) are
                // rewritten by the normal scan instead.
                if top_level_join_keyword(inner) {
                    out.push_str(&sql[i..after + 1]);
                    i = after + 1;
                    break;
                }
                // A parenthesized table list that is a JOIN operand keeps its
                // grouping: `(t3, t4) LEFT JOIN (t1, t2)` is not the same as
                // `t3, t4 LEFT JOIN t1, t2`. Nest it as CROSS JOINs instead.
                // A single table needs no grouping, and sqlparser's NestedJoin
                // requires a join inside the parens, so unwrap it.
                if follows_join_keyword(bytes, close) {
                    out.push_str(&sql[i..after]);
                    match cross_join_comma_list(inner) {
                        Some(body) => {
                            out.push('(');
                            out.push_str(&body);
                            out.push(')');
                        }
                        None => {
                            out.push(' ');
                            out.push_str(inner);
                        }
                    }
                    i = close;
                    continue;
                }
                // Emit whitespace between FROM and unwrapped body, then body.
                out.push_str(&sql[i..after]);
                out.push(' ');
                out.push_str(inner);
                i = close;
                // Continue unwrapping `((t))`.
            }
            continue;
        }
        if keyword_at(bytes, i, "JOIN") {
            out.push_str(&sql[i..i + 4]);
            i += 4;
            if previous_word_is_for(bytes, i - 4) {
                continue;
            }
            let after = skip_ws_and_comments(bytes, i);
            if after < bytes.len() && bytes[after] == b'(' {
                let close = skip_balanced(bytes, after);
                if close > after + 1 {
                    let inner = sql[after + 1..close - 1].trim();
                    let inner_bytes = inner.as_bytes();
                    let start = skip_ws_and_comments(inner_bytes, 0);
                    let derived = keyword_at(inner_bytes, start, "SELECT")
                        || keyword_at(inner_bytes, start, "WITH")
                        || keyword_at(inner_bytes, start, "VALUES")
                        || keyword_at(inner_bytes, start, "TABLE");
                    if !derived {
                        // MySQL allows a table alias inside the parens
                        // (`JOIN (t0 AS ref_1) ON …`); sqlparser only takes
                        // the alias after the closing paren.
                        if top_level_join_keyword(inner) {
                            out.push_str(&sql[i..after + 1]);
                            i = after + 1;
                            continue;
                        }
                        if let Some(body) = cross_join_comma_list(inner) {
                            out.push_str(&sql[i..after]);
                            out.push('(');
                            out.push_str(&body);
                            out.push(')');
                            i = close;
                            continue;
                        }
                        out.push_str(&sql[i..after]);
                        out.push(' ');
                        out.push_str(inner);
                        i = close;
                        continue;
                    }
                }
            }
            continue;
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// True when the identifier word immediately before `pos` (skipping whitespace)
/// is FOR (e.g. `USE INDEX FOR JOIN (...)`).
fn previous_word_is_for(bytes: &[u8], pos: usize) -> bool {
    let mut end = pos;
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let start = end.saturating_sub(3);
    end >= 3 && bytes[start..end].eq_ignore_ascii_case(b"FOR")
}

/// True when the next token after a parenthesized table group starts a JOIN.
fn follows_join_keyword(bytes: &[u8], close: usize) -> bool {
    let after = skip_ws_and_comments(bytes, close);
    [
        "JOIN",
        "LEFT",
        "RIGHT",
        "INNER",
        "OUTER",
        "CROSS",
        "NATURAL",
        "STRAIGHT_JOIN",
    ]
    .iter()
    .any(|kw| keyword_at(bytes, after, kw))
}

/// Rewrite a top-level comma table list into explicit CROSS JOINs so it can be
/// nested in parentheses: `t1, t2` → `t1 CROSS JOIN t2`. Returns `None` when
/// the text has no top-level comma (single table).
/// True when the parenthesized table group contains a JOIN at its top level,
/// i.e. it is a join expression whose parentheses must be preserved.
fn top_level_join_keyword(inner: &str) -> bool {
    let bytes = inner.as_bytes();
    let mut depth = 0i32;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b'\'' | b'"' | b'`' => {
                let quote = c;
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' && quote != b'`' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == quote {
                        if i + 1 < bytes.len() && bytes[i + 1] == quote {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                i += 1;
                continue;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i += 2;
                continue;
            }
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        if depth == 0 && (keyword_at(bytes, i, "JOIN") || keyword_at(bytes, i, "STRAIGHT_JOIN")) {
            return true;
        }
        i += 1;
    }
    false
}

fn cross_join_comma_list(inner: &str) -> Option<String> {
    let bytes = inner.as_bytes();
    let mut out = String::with_capacity(inner.len() + 16);
    let mut depth = 0i32;
    let mut in_sq = false;
    let mut in_dq = false;
    let mut in_bt = false;
    let mut replaced = false;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        let ch = inner[i..].chars().next().unwrap();
        if in_sq || in_dq || in_bt {
            out.push(ch);
            let quote = match (in_sq, in_dq, in_bt) {
                (true, _, _) => b'\'',
                (_, true, _) => b'"',
                _ => b'`',
            };
            if c == b'\\' && !in_bt && i + 1 < bytes.len() {
                let esc = inner[i + 1..].chars().next().unwrap();
                out.push(esc);
                i += 1 + esc.len_utf8();
                continue;
            }
            if c == quote {
                in_sq = false;
                in_dq = false;
                in_bt = false;
            }
            i += ch.len_utf8();
            continue;
        }
        match c {
            b'\'' => in_sq = true,
            b'"' => in_dq = true,
            b'`' => in_bt = true,
            b'(' => depth += 1,
            b')' => depth -= 1,
            b',' if depth == 0 => {
                out.push_str(" CROSS JOIN ");
                replaced = true;
                i += 1;
                continue;
            }
            _ => {}
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    if replaced { Some(out) } else { None }
}

fn rewrite_lock_in_share_mode(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "LOCK") {
            let after_lock = skip_ws(bytes, i + 4);
            if keyword_at(bytes, after_lock, "IN") {
                let after_in = skip_ws(bytes, after_lock + 2);
                if keyword_at(bytes, after_in, "SHARE") {
                    let after_share = skip_ws(bytes, after_in + 5);
                    if keyword_at(bytes, after_share, "MODE") {
                        out.push_str("FOR SHARE");
                        i = after_share + 4;
                        continue;
                    }
                }
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// TiDB `GROUP BY expr [ASC|DESC]` (a noop in TiDB): sqlparser only accepts a
/// plain group expression, so a trailing `ASC`/`DESC` is dropped from each group
/// item and the feature is recorded for the session-level noop gate.
fn rewrite_group_by_order(sql: &str, ctx: &ParseContext) -> String {
    let bytes = sql.as_bytes();
    // Copy raw bytes: non-ASCII literals must survive untouched (decoding each
    // byte as a `char` would double-encode UTF-8 multibyte sequences).
    let mut out: Vec<u8> = Vec::with_capacity(sql.len());
    let mut i = 0;
    let mut depth = 0i32;
    // Parenthesis depth at which the active `GROUP BY` clause started.
    let mut group_by: Option<i32> = None;
    let mut saw_group = false;
    while i < bytes.len() {
        let ch = bytes[i] as char;
        if ch == '\'' || ch == '"' || ch == '`' {
            let quote = ch;
            out.push(bytes[i]);
            i += 1;
            while i < bytes.len() {
                let c = bytes[i] as char;
                out.push(bytes[i]);
                i += 1;
                if c == quote {
                    // A doubled quote stays inside the literal.
                    if i < bytes.len() && bytes[i] as char == quote {
                        out.push(bytes[i]);
                        i += 1;
                        continue;
                    }
                    break;
                }
            }
            continue;
        }
        if ch == '-' && i + 1 < bytes.len() && bytes[i + 1] as char == '-' {
            let start = i;
            while i < bytes.len() && bytes[i] as char != '\n' {
                i += 1;
            }
            out.extend_from_slice(&bytes[start..i]);
            continue;
        }
        if ch == '/' && i + 1 < bytes.len() && bytes[i + 1] as char == '*' {
            let start = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] as char == '*' && bytes[i + 1] as char == '/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.extend_from_slice(&bytes[start..i]);
            continue;
        }
        match ch {
            '(' => {
                depth += 1;
                out.push(bytes[i]);
                i += 1;
                continue;
            }
            ')' => {
                depth -= 1;
                if let Some(start) = group_by
                    && depth < start
                {
                    group_by = None;
                }
                out.push(bytes[i]);
                i += 1;
                continue;
            }
            _ => {}
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            while i < bytes.len()
                && ((bytes[i] as char).is_ascii_alphanumeric() || bytes[i] as char == '_')
            {
                i += 1;
            }
            let upper = sql[start..i].to_ascii_uppercase();
            if let Some(start_depth) = group_by
                && depth == start_depth
            {
                if upper == "ASC" || upper == "DESC" {
                    ctx.pending_group_by_order.set(true);
                    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    continue;
                }
                // The group-by item list ends at the next clause keyword.
                if matches!(
                    upper.as_str(),
                    "ORDER"
                        | "HAVING"
                        | "LIMIT"
                        | "WINDOW"
                        | "UNION"
                        | "FOR"
                        | "LOCK"
                        | "INTO"
                        | "PROCEDURE"
                        | "WITH"
                        | "GROUP"
                ) {
                    group_by = None;
                }
            }
            if upper == "GROUP" {
                saw_group = true;
            } else if upper == "BY" && saw_group {
                saw_group = false;
                group_by = Some(depth);
            } else {
                saw_group = false;
            }
            out.extend_from_slice(&bytes[start..i]);
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out)
        .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned())
}

/// `.78$123` is a numeric literal with an implicit `$123` alias. If an
/// operator follows the alias (`select .78$421+1`), MySQL reports 1064 at the
/// operator; detect it on the original text so the column position matches.
fn reject_dot_numeric_alias_trailing(sql: &str) -> Result<()> {
    let bytes = sql.as_bytes();
    let ident_part = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' || b == b'"' || b == b'`' {
            let quote = b;
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                i += 1;
                if c == b'\\' && quote != b'`' && i < bytes.len() {
                    i += 1;
                } else if c == quote {
                    if i < bytes.len() && bytes[i] == quote {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            continue;
        }
        if b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    break;
                }
                i += 1;
            }
            continue;
        }
        let prev = if i == 0 { None } else { Some(bytes[i - 1]) };
        let at_boundary = prev
            .is_none_or(|p| !(p.is_ascii_alphanumeric() || p == b'_' || p == b'$' || p == b'.'));
        if b == b'.' && at_boundary && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j < bytes.len()
                && (bytes[j] == b'$' || bytes[j] == b'_' || bytes[j].is_ascii_alphabetic())
            {
                let is_exp = if bytes[j] == b'e' || bytes[j] == b'E' {
                    let mut m = j + 1;
                    if m < bytes.len() && (bytes[m] == b'+' || bytes[m] == b'-') {
                        m += 1;
                    }
                    m < bytes.len() && bytes[m].is_ascii_digit()
                } else {
                    false
                };
                if !is_exp {
                    let mut end = j;
                    while end < bytes.len() && ident_part(bytes[end]) {
                        end += 1;
                    }
                    let mut k = end;
                    while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    if k < bytes.len()
                        && matches!(
                            bytes[k],
                            b'+' | b'-'
                                | b'*'
                                | b'/'
                                | b'%'
                                | b'='
                                | b'<'
                                | b'>'
                                | b'!'
                                | b'|'
                                | b'&'
                                | b'^'
                        )
                        && !(bytes[k] == b'-' && k + 1 < bytes.len() && bytes[k + 1] == b'-')
                        && !(bytes[k] == b'/' && k + 1 < bytes.len() && bytes[k + 1] == b'*')
                    {
                        return Err(tidb_syntax_error_at(sql, k));
                    }
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }
    Ok(())
}

fn rewrite_numeric_prefixed_identifiers(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        // Copy string literals verbatim.
        if b == b'\'' || b == b'"' {
            let start = i;
            let quote = b;
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                i += 1;
                if c == b'\\' && quote == b'\'' && i < bytes.len() {
                    i += 1;
                } else if c == quote {
                    if i < bytes.len() && bytes[i] == quote {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            out.push_str(&sql[start..i]);
            continue;
        }
        // Copy backtick-quoted identifiers verbatim.
        if b == b'`' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                i += 1;
                if c == b'`' {
                    if i < bytes.len() && bytes[i] == b'`' {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            out.push_str(&sql[start..i]);
            continue;
        }
        // Copy line comments verbatim.
        if (b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-') || b == b'#' {
            let start = i;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            out.push_str(&sql[start..i]);
            continue;
        }
        // Copy block comments verbatim.
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i < bytes.len() {
                if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    i += 2;
                    break;
                }
                i += 1;
            }
            out.push_str(&sql[start..i]);
            continue;
        }
        // `.78$123`: sqlparser's numeric-prefix tokenizer would fold the `$123`
        // alias into a single Word token; keep the number and separate the alias.
        if b == b'.' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
            let prev = if i == 0 { None } else { Some(bytes[i - 1]) };
            let at_boundary = prev.is_none_or(|p| {
                !(p.is_ascii_alphanumeric() || p == b'_' || p == b'$' || p == b'.')
            });
            if at_boundary {
                let mut j = i + 1;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j < bytes.len()
                    && (bytes[j] == b'$' || bytes[j] == b'_' || bytes[j].is_ascii_alphabetic())
                {
                    let is_exp = if bytes[j] == b'e' || bytes[j] == b'E' {
                        let mut m = j + 1;
                        if m < bytes.len() && (bytes[m] == b'+' || bytes[m] == b'-') {
                            m += 1;
                        }
                        m < bytes.len() && bytes[m].is_ascii_digit()
                    } else {
                        false
                    };
                    if !is_exp {
                        let mut end = j;
                        while end < bytes.len()
                            && (bytes[end].is_ascii_alphanumeric()
                                || bytes[end] == b'_'
                                || bytes[end] == b'$')
                        {
                            end += 1;
                        }
                        out.push_str(&sql[i..j]);
                        out.push(' ');
                        out.push_str(&sql[j..end]);
                        i = end;
                        continue;
                    }
                }
            }
        }
        if b.is_ascii_digit() {
            let prev = if i == 0 { None } else { Some(bytes[i - 1]) };
            // `t.1e`: a table-qualified column name may start with digits. Only
            // a dot preceded by an identifier (not by a digit, as in `1.2e3`)
            // makes the following token an identifier rather than a number.
            let qualified_after_dot = prev == Some(b'.')
                && i >= 2
                && (bytes[i - 2].is_ascii_alphabetic()
                    || bytes[i - 2] == b'_'
                    || bytes[i - 2] == b'`');
            if qualified_after_dot {
                let mut j = i;
                while j < bytes.len()
                    && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_' || bytes[j] == b'$')
                {
                    j += 1;
                }
                let tok = &sql[i..j];
                out.push('`');
                out.push_str(tok);
                out.push('`');
                i = j;
                continue;
            }
            let at_boundary = prev.is_none_or(|p| {
                !(p.is_ascii_alphanumeric() || p == b'_' || p == b'$' || p == b'.')
            });
            if at_boundary {
                let start = i;
                let mut j = i;
                while j < bytes.len()
                    && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_' || bytes[j] == b'$')
                {
                    j += 1;
                }
                let tok = &sql[start..j];
                let has_alpha = tok
                    .bytes()
                    .any(|c| c.is_ascii_alphabetic() || c == b'_' || c == b'$');
                if has_alpha {
                    let is_hex_bin = (tok.starts_with("0x") || tok.starts_with("0X"))
                        && tok[2..].bytes().all(|c| c.is_ascii_hexdigit() || c == b'_');
                    let is_bin = (tok.starts_with("0b") || tok.starts_with("0B"))
                        && tok[2..]
                            .bytes()
                            .all(|c| c == b'0' || c == b'1' || c == b'_');
                    let is_exp = {
                        let digits_end = tok.bytes().take_while(|c| c.is_ascii_digit()).count();
                        let rest = &tok[digits_end..];
                        if rest.starts_with('e') || rest.starts_with('E') {
                            let mut k = 1;
                            let rb = rest.as_bytes();
                            if k < rb.len() && (rb[k] == b'+' || rb[k] == b'-') {
                                k += 1;
                            }
                            k < rb.len() && rb[k..].iter().all(|c| c.is_ascii_digit() || *c == b'_')
                        } else {
                            false
                        }
                    };
                    let is_trailing_exp_sign = {
                        let digits_end = tok.bytes().take_while(|c| c.is_ascii_digit()).count();
                        let rest = &tok[digits_end..];
                        (rest == "e" || rest == "E")
                            && j + 1 < bytes.len()
                            && (bytes[j] == b'+' || bytes[j] == b'-')
                            && bytes[j + 1].is_ascii_digit()
                    };
                    // A digit-led word followed by `(` is a function call in
                    // TiDB; leave it unquoted so sqlparser splits it and
                    // `tidb_parse_error` can report TiDB's error position.
                    let followed_by_paren = {
                        let mut k = j;
                        while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                            k += 1;
                        }
                        k < bytes.len() && bytes[k] == b'('
                    };
                    if !(is_hex_bin || is_bin || is_exp || is_trailing_exp_sign)
                        && !followed_by_paren
                    {
                        out.push('`');
                        out.push_str(tok);
                        out.push('`');
                        i = j;
                        continue;
                    }
                }
                out.push_str(tok);
                i = j;
                continue;
            }
        }
        // Copy one UTF-8 character.
        let ch_len = sql[i..].chars().next().map_or(1, |c| c.len_utf8());
        out.push_str(&sql[i..i + ch_len]);
        i += ch_len;
    }
    out
}

/// MySQL's tokenizer treats `@` as an identifier character, so an unquoted
/// `user@host` collapses into one identifier, while a backtick-quoted user
/// followed by an unquoted `@host` is rejected at `@`. Quote both unquoted
/// account parts in `DEFINER = user@host` so sqlparser yields `UserHost`.
fn quote_definer_accounts(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' || b == b'"' {
            let start = i;
            let quote = b;
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                i += 1;
                if c == b'\\' && quote == b'\'' && i < bytes.len() {
                    i += 1;
                } else if c == quote {
                    if i < bytes.len() && bytes[i] == quote {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            out.push_str(&sql[start..i]);
            continue;
        }
        if b == b'`' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                i += 1;
                if c == b'`' {
                    if i < bytes.len() && bytes[i] == b'`' {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            out.push_str(&sql[start..i]);
            continue;
        }
        if (b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-') || b == b'#' {
            let start = i;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            out.push_str(&sql[start..i]);
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i < bytes.len() {
                if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    i += 2;
                    break;
                }
                i += 1;
            }
            out.push_str(&sql[start..i]);
            continue;
        }
        if keyword_at(bytes, i, "DEFINER") {
            let mut k = skip_ws(bytes, i + "DEFINER".len());
            if k < bytes.len() && bytes[k] == b'=' {
                k = skip_ws(bytes, k + 1);
                let user_start = k;
                let user_quoted = k < bytes.len() && matches!(bytes[k], b'\'' | b'"' | b'`');
                if user_quoted {
                    let q = bytes[k];
                    k += 1;
                    while k < bytes.len() {
                        if bytes[k] == b'\\' && q == b'\'' && k + 1 < bytes.len() {
                            k += 2;
                            continue;
                        }
                        if bytes[k] == q {
                            k += 1;
                            if k < bytes.len() && bytes[k] == q {
                                k += 1;
                                continue;
                            }
                            break;
                        }
                        k += 1;
                    }
                } else {
                    while k < bytes.len() && is_definer_account_byte(bytes[k]) {
                        k += 1;
                    }
                }
                if k > user_start {
                    let at = skip_ws(bytes, k);
                    if at < bytes.len() && bytes[at] == b'@' {
                        let host_start = skip_ws(bytes, at + 1);
                        let mut host_end = host_start;
                        let host_quoted = host_start < bytes.len()
                            && matches!(bytes[host_start], b'\'' | b'"' | b'`');
                        if host_quoted {
                            let q = bytes[host_start];
                            host_end += 1;
                            while host_end < bytes.len() {
                                if bytes[host_end] == b'\\'
                                    && q == b'\''
                                    && host_end + 1 < bytes.len()
                                {
                                    host_end += 2;
                                    continue;
                                }
                                if bytes[host_end] == q {
                                    host_end += 1;
                                    if host_end < bytes.len() && bytes[host_end] == q {
                                        host_end += 1;
                                        continue;
                                    }
                                    break;
                                }
                                host_end += 1;
                            }
                        } else {
                            while host_end < bytes.len() && is_definer_account_byte(bytes[host_end])
                            {
                                host_end += 1;
                            }
                        }
                        if host_end > host_start {
                            out.push_str(&sql[i..user_start]);
                            if user_quoted {
                                out.push_str(&sql[user_start..k]);
                            } else {
                                out.push('`');
                                out.push_str(&sql[user_start..k]);
                                out.push('`');
                            }
                            out.push_str(&sql[k..at]);
                            out.push('@');
                            out.push_str(&sql[at + 1..host_start]);
                            if host_quoted {
                                out.push_str(&sql[host_start..host_end]);
                            } else {
                                out.push('`');
                                out.push_str(&sql[host_start..host_end]);
                                out.push('`');
                            }
                            i = host_end;
                            continue;
                        }
                    }
                }
            }
        }
        let ch_len = sql[i..].chars().next().map_or(1, |c| c.len_utf8());
        out.push_str(&sql[i..i + ch_len]);
        i += ch_len;
    }
    out
}

fn is_definer_account_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'%' | b'.' | b'-')
}

fn rewrite_begin_pessimistic(sql: &str) -> (String, Vec<bool>) {
    let mut out = String::with_capacity(sql.len());
    let mut flags = Vec::new();
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "START") {
            let after_start = skip_ws(bytes, i + 5);
            if keyword_at(bytes, after_start, "TRANSACTION") {
                let after_txn = skip_ws(bytes, after_start + "TRANSACTION".len());
                let pessimistic = keyword_at(bytes, after_txn, "PESSIMISTIC");
                let optimistic = !pessimistic && keyword_at(bytes, after_txn, "OPTIMISTIC");
                flags.push(pessimistic);
                out.push_str(&sql[i..after_start + "TRANSACTION".len()]);
                i = if pessimistic {
                    after_txn + "PESSIMISTIC".len()
                } else if optimistic {
                    after_txn + "OPTIMISTIC".len()
                } else {
                    after_start + "TRANSACTION".len()
                };
                continue;
            }
        }
        if keyword_at(bytes, i, "BEGIN") {
            let after = skip_ws(bytes, i + 5);
            let pessimistic = keyword_at(bytes, after, "PESSIMISTIC");
            let optimistic = !pessimistic && keyword_at(bytes, after, "OPTIMISTIC");
            flags.push(pessimistic);
            out.push_str("BEGIN");
            i = if pessimistic {
                after + "PESSIMISTIC".len()
            } else if optimistic {
                after + "OPTIMISTIC".len()
            } else {
                i + 5
            };
            continue;
        }
        out.push(sql[i..].chars().next().unwrap());
        i += sql[i..].chars().next().unwrap().len_utf8();
    }
    (out, flags)
}

/// MySQL `UPDATE t1, (SELECT ...) t2 SET ...` — sqlparser only accepts a single
/// table-with-joins before SET. Rewrite the simple derived-table arm into a
/// JOIN against its base table when the subquery is a plain projection.
fn rewrite_update_comma_join(sql: &str, ctx: &ParseContext) -> Result<String> {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "UPDATE")
            && let Some((fragment, end)) = rewrite_one_update_comma_join(sql, i, ctx)?
        {
            out.push_str(&fragment);
            i = end;
            continue;
        }
        i = push_sql_char(&mut out, sql, i);
    }
    Ok(out)
}

fn rewrite_one_update_comma_join(
    sql: &str,
    start: usize,
    ctx: &ParseContext,
) -> Result<Option<(String, usize)>> {
    let bytes = sql.as_bytes();
    let mut j = start + "UPDATE".len();
    let mut depth = 0i32;
    let mut set_pos = None;
    while j < bytes.len() {
        match bytes[j] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            b';' => break,
            _ if depth == 0 && keyword_at(bytes, j, "SET") => {
                set_pos = Some(j);
                break;
            }
            _ => {}
        }
        j += 1;
    }
    let Some(set_pos) = set_pos else {
        return Ok(None);
    };
    let mut commas = Vec::new();
    let mut d = 0i32;
    let mut k = start + "UPDATE".len();
    while k < set_pos {
        match bytes[k] {
            b'(' => d += 1,
            b')' => d -= 1,
            b',' if d == 0 => commas.push(k),
            _ => {}
        }
        k += 1;
    }
    if commas.is_empty() {
        return Ok(None);
    }
    let mut fragment = String::with_capacity(set_pos - start + 32);
    fragment.push_str(&sql[start..commas[0]]);
    for (pos, &comma) in commas.iter().enumerate() {
        let end = commas.get(pos + 1).copied().unwrap_or(set_pos);
        // Each arm is either a simple derived table or a plain table
        // reference (`UPDATE t1, t2, t3 SET …`); anything else stays
        // unsupported.
        let arm = &sql[comma + 1..end];
        let (text, cond) = match rewrite_simple_derived_update_side(arm) {
            Some(right) => {
                if let Some(alias) = derived_update_alias(arm) {
                    ctx.derived_update_aliases.borrow_mut().push(alias);
                }
                right
            }
            None => match simple_update_table_side(arm) {
                Some(right) => (right, None),
                // A derived arm the flattener cannot follow (DISTINCT,
                // aggregation, …) stays a subquery: the JOIN keeps its own
                // scope, and lowering turns it into an inline CTE.
                None if is_derived_update_side(arm) => (arm.trim().to_string(), None),
                None => return Ok(None),
            },
        };
        fragment.push_str(" JOIN ");
        fragment.push_str(&text);
        match cond {
            // A derived table with a `WHERE` is flattened into its base table;
            // its predicate joins as the ON condition (inner join, so this is
            // equivalent to merging it into the outer WHERE).
            Some(cond) => fragment.push_str(&format!(" ON ({cond}) ")),
            None => fragment.push_str(" ON TRUE "),
        }
    }
    Ok(Some((fragment, set_pos)))
}

/// Plain table reference for the right arm of a comma join: `t2` or `t2 alias`
/// (identifiers may be schema-qualified / backtick-quoted).
fn simple_update_table_side(item: &str) -> Option<String> {
    let text = item.trim();
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let names: Vec<&str> = match tokens.as_slice() {
        [name] => vec![name],
        [name, alias] => vec![name, alias],
        [name, as_kw, alias] if as_kw.eq_ignore_ascii_case("as") => vec![name, alias],
        _ => return None,
    };
    let identifier = |token: &str| {
        let token = token.trim_matches('`');
        !token.is_empty()
            && token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$' || c == '.')
    };
    if !names.iter().all(|token| identifier(token)) {
        return None;
    }
    Some(text.to_string())
}

/// Alias of a simple derived UPDATE arm: `(SELECT …) [AS] t2` → `t2`.
fn derived_update_alias(item: &str) -> Option<String> {
    let text = item.trim();
    let close = text.rfind(')')?;
    let mut rest = text[close + 1..].trim();
    if rest.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("as")) {
        rest = rest[2..].trim_start();
    }
    let alias = rest.trim_matches('`');
    (!alias.is_empty()).then(|| alias.to_string())
}

/// Whether a comma-UPDATE arm is a parenthesized derived table with an alias
/// the flattener refused to rewrite (`(SELECT DISTINCT …) t2`). Such an arm
/// stays a subquery in the JOIN: unlike a plain projection, folding it into
/// the base table would change the rows it contributes.
fn is_derived_update_side(item: &str) -> bool {
    let text = item.trim();
    let Some(close) = text.rfind(')') else {
        return false;
    };
    if !text.starts_with('(') || close == 0 {
        return false;
    }
    let mut alias = text[close + 1..].trim();
    if alias.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("as")) {
        alias = alias[2..].trim_start();
    }
    let alias = alias.trim_matches('`');
    !alias.is_empty() && alias.split_whitespace().count() == 1
}

/// `(SELECT a, b FROM t) t2` → `t t2` when the subquery only projects base
/// columns with no grouping, ordering, or limit. A `WHERE` clause is kept as
/// the returned second element so the caller can splice it into the JOIN's
/// `ON` condition; the alias stays on the base table so outer references still
/// resolve.
fn rewrite_simple_derived_update_side(item: &str) -> Option<(String, Option<String>)> {
    let text = item.trim();
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if !text[..open].trim().is_empty() {
        return None;
    }
    let mut alias = text[close + 1..].trim();
    if alias.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("as")) {
        alias = alias[2..].trim_start();
    }
    if alias.is_empty() || alias.split_whitespace().count() != 1 {
        return None;
    }
    let inner = &text[open + 1..close];
    let stmts = Parser::parse_sql(&dialect(), inner).ok()?;
    let [SqlStatement::Query(query)] = stmts.as_slice() else {
        return None;
    };
    if query.with.is_some() {
        return None;
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    if select.having.is_some()
        || query.order_by.is_some()
        || query.limit_clause.is_some()
        || select.from.len() != 1
        || !select.from[0].joins.is_empty()
        || select.distinct.is_some()
        || !matches!(select.group_by, GroupByExpr::Expressions(ref e, ref m) if e.is_empty() && m.is_empty())
    {
        return None;
    }
    if !select.projection.iter().all(|field| {
        matches!(
            field,
            SelectItem::UnnamedExpr(Expr::Identifier(_))
                | SelectItem::UnnamedExpr(Expr::CompoundIdentifier(_))
                | SelectItem::Wildcard(_)
        )
    }) {
        return None;
    }
    let TableFactor::Table {
        name, alias: None, ..
    } = &select.from[0].relation
    else {
        return None;
    };
    // The derived predicate moves out of the subquery's scope, so bind its
    // unqualified columns to the derived alias (the alias stays on the base
    // table). A subquery inside the predicate has its own scope and a shape
    // this text rewrite cannot follow, so those arms stay unsupported.
    let base = name
        .0
        .last()
        .map(|part| match part {
            sqlparser::ast::ObjectNamePart::Identifier(ident) => ident.value.clone(),
            sqlparser::ast::ObjectNamePart::Function(func) => func.name.value.clone(),
        })
        .unwrap_or_default();
    let cond = match &select.selection {
        None => None,
        Some(selection) => {
            let mut selection = selection.clone();
            if !qualify_derived_columns(&mut selection, alias, &base) {
                return None;
            }
            Some(selection.to_string())
        }
    };
    Some((format!("{name} {alias}"), cond))
}

/// Bind every column reference in a derived-table predicate to `alias`:
/// unqualified columns gain the alias, and columns written against the base
/// table (`t1.c`) are renamed, because the flattened join arm carries the
/// derived alias while the executor evaluates the `ON` against it.
/// Returns `false` for expression shapes whose scope this rewrite cannot
/// follow (subqueries, and constructs with unhandled sub-expressions).
fn qualify_derived_columns(expr: &mut Expr, alias: &str, base: &str) -> bool {
    match expr {
        Expr::Identifier(ident) => {
            let column = ident.clone();
            *expr = Expr::CompoundIdentifier(vec![sqlparser::ast::Ident::new(alias), column]);
            true
        }
        Expr::CompoundIdentifier(parts) => {
            if parts.len() == 2 && parts[0].value.eq_ignore_ascii_case(base) {
                parts[0] = sqlparser::ast::Ident::new(alias);
            }
            true
        }
        Expr::Value(_) => true,
        Expr::BinaryOp { left, right, .. } => {
            qualify_derived_columns(left, alias, base)
                && qualify_derived_columns(right, alias, base)
        }
        Expr::UnaryOp { expr, .. }
        | Expr::Nested(expr)
        | Expr::Cast { expr, .. }
        | Expr::IsNull(expr)
        | Expr::IsNotNull(expr)
        | Expr::IsTrue(expr)
        | Expr::IsNotTrue(expr)
        | Expr::IsFalse(expr)
        | Expr::IsNotFalse(expr)
        | Expr::IsUnknown(expr)
        | Expr::IsNotUnknown(expr) => qualify_derived_columns(expr, alias, base),
        Expr::Between {
            expr, low, high, ..
        } => {
            qualify_derived_columns(expr, alias, base)
                && qualify_derived_columns(low, alias, base)
                && qualify_derived_columns(high, alias, base)
        }
        Expr::InList { expr, list, .. } => {
            qualify_derived_columns(expr, alias, base)
                && list
                    .iter_mut()
                    .all(|item| qualify_derived_columns(item, alias, base))
        }
        Expr::Function(function) => match &mut function.args {
            FunctionArguments::List(list) => list.args.iter_mut().all(|arg| match arg {
                FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) => {
                    qualify_derived_columns(expr, alias, base)
                }
                _ => false,
            }),
            _ => false,
        },
        _ => false,
    }
}

/// Whether `i` is the first token of a statement (only whitespace after the
/// previous `;`), so qualified identifiers like `db.admin` are not mistaken
/// for an `ADMIN` command.
fn at_statement_start(bytes: &[u8], i: usize) -> bool {
    let mut j = i;
    while j > 0 && bytes[j - 1].is_ascii_whitespace() {
        j -= 1;
    }
    j == 0 || bytes[j - 1] == b';'
}

fn keyword_at(bytes: &[u8], i: usize, keyword: &str) -> bool {
    let end = i + keyword.len();
    if end > bytes.len() {
        return false;
    }
    if i > 0 && is_ident_byte(bytes[i - 1]) {
        return false;
    }
    if end < bytes.len() && is_ident_byte(bytes[end]) {
        return false;
    }
    bytes[i..end].eq_ignore_ascii_case(keyword.as_bytes())
}

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn is_ident_byte(b: u8) -> bool {
    // UTF-8 continuation/lead bytes (>= 0x80) are part of an identifier: TiDB
    // accepts non-ASCII names such as `表`.
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// Skip an optional index name after `PRIMARY KEY` / `KEY` / `INDEX`.
fn skip_index_name(bytes: &[u8], mut i: usize) -> usize {
    if i < bytes.len() && bytes[i] == b'`' {
        i += 1;
        while i < bytes.len() && bytes[i] != b'`' {
            i += 1;
        }
        return skip_ws(bytes, (i + 1).min(bytes.len()));
    }
    while i < bytes.len() && (is_ident_byte(bytes[i]) || bytes[i] == b'$') {
        i += 1;
    }
    skip_ws(bytes, i)
}

/// Copy one UTF-8 character from `sql` at byte offset `i` into `out`.
/// Rewrites must not use `bytes[i] as char` — that Latin-1-recodes multi-byte UTF-8.
fn push_sql_char(out: &mut String, sql: &str, i: usize) -> usize {
    let ch = sql[i..].chars().next().expect("sql index in bounds");
    out.push(ch);
    i + ch.len_utf8()
}

/// sqlparser rejects TiDB `ANALYZE TABLE t INDEX idx [, idx2]` and
/// `ANALYZE TABLE t1, t2 ALL COLUMNS`. Strip INDEX / ALL COLUMNS / extra
/// tables and re-attach after lower. Returns `(indexes, table_names)`.
/// TiDB analyze options after the object list: `WITH <n> BUCKETS` and/or
/// `WITH <n> TOPN` (comma-separated, any order). Returns the position after
/// the options plus the requested histogram bucket / TopN sizes.
fn read_analyze_options(bytes: &[u8], sql: &str, k: usize) -> (usize, Option<u64>, Option<u64>) {
    let start_pos = skip_ws(bytes, k);
    if !keyword_at(bytes, start_pos, "WITH") {
        return (start_pos, None, None);
    }
    let mut p = skip_ws(bytes, start_pos + "WITH".len());
    let mut buckets = None;
    let mut topn = None;
    loop {
        let start = p;
        while p < bytes.len() && bytes[p].is_ascii_digit() {
            p += 1;
        }
        let digits = &sql[start..p];
        let Ok(count) = digits.parse::<u64>() else {
            return (start_pos, None, None);
        };
        let after = skip_ws(bytes, p);
        if keyword_at(bytes, after, "BUCKETS") {
            buckets = Some(count);
            p = skip_ws(bytes, after + "BUCKETS".len());
        } else if keyword_at(bytes, after, "TOPN") {
            topn = Some(count);
            p = skip_ws(bytes, after + "TOPN".len());
        } else {
            return (start_pos, None, None);
        }
        if p < bytes.len() && bytes[p] == b',' {
            p = skip_ws(bytes, p + 1);
            continue;
        }
        break;
    }
    (p, buckets, topn)
}

/// `(indexes, tables, buckets, topn)` per `ANALYZE` table target; `None`
/// mirrors the analyzer list for targets without explicit options.
type AnalyzeTableExtras = Vec<
    Option<(
        Vec<String>,
        Vec<String>,
        Vec<String>,
        Option<u64>,
        Option<u64>,
    )>,
>;

/// Read a comma-separated identifier list after an `ANALYZE` keyword
/// (`INDEX idx1, idx2` / `COLUMNS c1, c2`). Returns the names and the offset
/// after the list.
fn read_analyze_name_list(bytes: &[u8], mut k: usize) -> (Vec<String>, usize) {
    let mut names = Vec::new();
    loop {
        let (name, next) = read_quoted_or_ident(bytes, k);
        if name.is_empty() {
            break;
        }
        names.push(name);
        k = skip_ws(bytes, next);
        if k < bytes.len() && bytes[k] == b',' {
            k = skip_ws(bytes, k + 1);
            continue;
        }
        break;
    }
    (names, k)
}

fn extract_analyze_index(sql: &str) -> Result<(String, AnalyzeTableExtras)> {
    let bytes = sql.as_bytes();
    let mut out = String::new();
    let mut extras = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "ANALYZE") {
            let after = skip_ws(bytes, i + "ANALYZE".len());
            // TiDB v7.5 removed incremental analyze; the parser still accepts
            // the syntax and fails with 1105 (executor/analyze.test).
            if keyword_at(bytes, after, "INCREMENTAL") {
                return Err(Error::new(
                    ERR_UNKNOWN_ERROR,
                    "the incremental analyze feature has already been removed in TiDB v7.5.0, \
                     so this will have no effect",
                ));
            }
            if keyword_at(bytes, after, "TABLE") {
                let tables_start = skip_ws(bytes, after + "TABLE".len());
                let mut j = tables_start;
                let mut table_names = Vec::new();
                loop {
                    let name_start = j;
                    j = skip_ident_or_quoted(bytes, j);
                    j = skip_ws(bytes, j);
                    if j < bytes.len() && bytes[j] == b'.' {
                        j = skip_ident_or_quoted(bytes, skip_ws(bytes, j + 1));
                        j = skip_ws(bytes, j);
                    }
                    let raw = sql[name_start..j].trim().trim_matches('`').to_string();
                    if !raw.is_empty() {
                        // Keep unqualified name for TableName::new.
                        let name = raw
                            .rsplit('.')
                            .next()
                            .unwrap_or(&raw)
                            .trim_matches('`')
                            .to_string();
                        table_names.push(name);
                    }
                    if j < bytes.len() && bytes[j] == b',' {
                        j = skip_ws(bytes, j + 1);
                        continue;
                    }
                    break;
                }
                let first_end = {
                    // End of first table token for sqlparser rewrite.
                    let mut k = tables_start;
                    k = skip_ident_or_quoted(bytes, k);
                    k = skip_ws(bytes, k);
                    if k < bytes.len() && bytes[k] == b'.' {
                        k = skip_ident_or_quoted(bytes, skip_ws(bytes, k + 1));
                    }
                    k
                };
                // TiDB writes `PARTITION p0, p1` without parentheses while
                // sqlparser expects `PARTITION (p0, p1)`.
                let mut partitions: Option<Vec<String>> = None;
                if keyword_at(bytes, j, "PARTITION") {
                    let (names, k) =
                        read_analyze_name_list(bytes, skip_ws(bytes, j + "PARTITION".len()));
                    j = skip_ws(bytes, k);
                    partitions = Some(names);
                }
                let mut indexes = Vec::new();
                if keyword_at(bytes, j, "INDEX") {
                    let (names, k) =
                        read_analyze_name_list(bytes, skip_ws(bytes, j + "INDEX".len()));
                    indexes = names;
                    j = skip_ws(bytes, k);
                }
                // TiDB `ANALYZE TABLE t ALL COLUMNS` — strip; full-table analyze.
                let mut columns: Option<Vec<String>> = None;
                if keyword_at(bytes, j, "ALL") {
                    let after_all = skip_ws(bytes, j + "ALL".len());
                    if keyword_at(bytes, after_all, "COLUMNS") {
                        j = skip_ws(bytes, after_all + "COLUMNS".len());
                        columns = Some(Vec::new());
                    }
                } else if keyword_at(bytes, j, "COLUMNS") {
                    let (names, k) =
                        read_analyze_name_list(bytes, skip_ws(bytes, j + "COLUMNS".len()));
                    columns = Some(names);
                    j = skip_ws(bytes, k);
                }
                push_analyze_head(&mut out, &sql[i..first_end], partitions.as_deref());
                let (k, buckets, topn) = read_analyze_options(bytes, sql, j);
                extras.push(Some((
                    indexes,
                    table_names,
                    columns.unwrap_or_default(),
                    buckets,
                    topn,
                )));
                i = k;
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    Ok((out, extras))
}

/// Emit the `ANALYZE TABLE t` head plus an optional TiDB partition list in
/// the parenthesized form sqlparser accepts.
fn push_analyze_head(out: &mut String, head: &str, partitions: Option<&[String]>) {
    out.push_str(head);
    let Some(names) = partitions.filter(|names| !names.is_empty()) else {
        return;
    };
    out.push_str(" PARTITION (");
    for (index, name) in names.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        out.push_str(name);
    }
    out.push(')');
}

/// sqlparser rejects MySQL `CREATE/DROP USER 'u'@'%'`, `SHOW CREATE USER` and
/// `GRANT … IDENTIFIED BY|REQUIRE …`.
fn extract_user_ddl(sql: &str) -> Result<(String, Vec<Option<Statement>>)> {
    let bytes = sql.as_bytes();
    let mut out = String::new();
    let mut ops = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        // Skip quoted spans and comments: keywords inside a string literal or
        // comment are data, not DDL (`… where query_sample_text like 'create
        // user%'` must not be rewritten).
        match bytes[i] {
            b'\'' | b'"' | b'`' => {
                let quote = bytes[i];
                let mut j = i + 1;
                while j < bytes.len() {
                    match bytes[j] {
                        b'\\' if quote != b'`' => j += 2,
                        b if b == quote => {
                            if quote != b'`' && bytes.get(j + 1) == Some(&quote) {
                                j += 2;
                                continue;
                            }
                            j += 1;
                            break;
                        }
                        _ => j += 1,
                    }
                }
                let end = j.min(bytes.len());
                out.push_str(&sql[i..end]);
                i = end;
                continue;
            }
            b'#' => {
                let mut j = i;
                while j < bytes.len() && bytes[j] != b'\n' {
                    j += 1;
                }
                out.push_str(&sql[i..j]);
                i = j;
                continue;
            }
            b'-' if bytes.get(i + 1) == Some(&b'-')
                && bytes.get(i + 2).is_none_or(|b| b.is_ascii_whitespace()) =>
            {
                let mut j = i;
                while j < bytes.len() && bytes[j] != b'\n' {
                    j += 1;
                }
                out.push_str(&sql[i..j]);
                i = j;
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let mut j = i + 2;
                while j + 1 < bytes.len() && !(bytes[j] == b'*' && bytes[j + 1] == b'/') {
                    j += 1;
                }
                let end = (j + 2).min(bytes.len());
                out.push_str(&sql[i..end]);
                i = end;
                continue;
            }
            _ => {}
        }
        if keyword_at(bytes, i, "SHOW") {
            let after_show = skip_ws(bytes, i + "SHOW".len());
            if keyword_at(bytes, after_show, "CREATE") {
                let after_create = skip_ws(bytes, after_show + "CREATE".len());
                if keyword_at(bytes, after_create, "USER") {
                    let (user, end) =
                        read_user_identity(bytes, skip_ws(bytes, after_create + "USER".len()))?;
                    out.push_str("SET NAMES '__sealdb_user__'");
                    ops.push(Some(Statement::Show(ShowStmt {
                        kind: ShowStmtKind::CreateUser,
                        db_name: None,
                        table: None,
                        user: Some(user),
                        using_roles: Vec::new(),
                        full: false,
                        pattern: None,
                        column: None,
                        var_scope: ShowVarScope::Session,
                        filter: None,
                    })));
                    i = end;
                    continue;
                }
            }
        }
        if keyword_at(bytes, i, "CREATE") {
            let after = skip_ws(bytes, i + "CREATE".len());
            if keyword_at(bytes, after, "USER") {
                let (stmt, end) = parse_create_user(bytes, after + "USER".len())?;
                out.push_str("SET NAMES '__sealdb_user__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
        }
        if keyword_at(bytes, i, "DROP") {
            let after = skip_ws(bytes, i + "DROP".len());
            if keyword_at(bytes, after, "USER") {
                let (stmt, end) = parse_drop_user(bytes, after + "USER".len())?;
                out.push_str("SET NAMES '__sealdb_user__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
        }
        if keyword_at(bytes, i, "ALTER") {
            let after = skip_ws(bytes, i + "ALTER".len());
            if keyword_at(bytes, after, "USER") {
                let (stmt, end) = parse_alter_user(bytes, after + "USER".len())?;
                out.push_str("SET NAMES '__sealdb_user__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    Ok((out, ops))
}

/// One `GRANT` statement's `(IDENTIFIED BY, REQUIRE, WITH GRANT OPTION)`
/// suffix; `None` when the statement carries no suffix.
type GrantAuthSuffix = Option<(Option<String>, Option<RequireClause>, bool)>;

/// `GRANT … IDENTIFIED BY 'pwd' | REQUIRE … | WITH GRANT OPTION` suffix that
/// sqlparser's GRANT grammar does not take. Rewrites each privilege grant to
/// its plain form and returns one entry per grant statement, aligned with the
/// lowered `Statement::Grant`s (`None` when the statement has no suffix).
fn extract_grant_auth_suffix(sql: &str) -> Result<(String, Vec<GrantAuthSuffix>)> {
    let bytes = sql.as_bytes();
    let mut out = String::new();
    let mut ops: Vec<GrantAuthSuffix> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "GRANT")
            && !preceded_by_keyword(bytes, i, "SHOW")
            && let Some(end) = statement_end(bytes, i)
            && let Some((suffix, has_on)) = scan_grant_suffix(bytes, i, end)
        {
            if !has_on {
                i = push_sql_char(&mut out, sql, i);
                continue;
            }
            match suffix {
                Some(start) => {
                    let (auth, require, with_grant) = parse_grant_auth_suffix(bytes, start, end)?;
                    out.push_str(sql[i..start].trim_end());
                    if with_grant {
                        out.push_str(" WITH GRANT OPTION");
                    }
                    ops.push(Some((auth, require, with_grant)));
                }
                None => {
                    out.push_str(&sql[i..end]);
                    ops.push(None);
                }
            }
            i = end;
            continue;
        }
        if let Some(end) = skip_comment_or_literal(bytes, i) {
            out.push_str(&sql[i..end]);
            i = end;
            continue;
        }
        i = push_sql_char(&mut out, sql, i);
    }
    Ok((out, ops))
}

/// End of the current statement (the `;` at the top level, or end of input).
fn statement_end(bytes: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i < bytes.len() {
        if let Some(end) = skip_comment_or_literal(bytes, i) {
            i = end;
            continue;
        }
        if bytes[i] == b';' {
            return Some(i);
        }
        i += 1;
    }
    Some(bytes.len())
}

/// For a `GRANT …` statement: whether it has an `ON` clause, and where the
/// trailing `IDENTIFIED` / `REQUIRE` clause starts (if any). `TO` before the
/// suffix keeps `GRANT role TO user` out.
fn scan_grant_suffix(bytes: &[u8], from: usize, end: usize) -> Option<(Option<usize>, bool)> {
    let mut i = from + "GRANT".len();
    let mut has_on = false;
    let mut after_to = false;
    while i < end {
        if let Some(next) = skip_comment_or_literal(bytes, i) {
            i = next;
            continue;
        }
        if keyword_at(bytes, i, "ON") {
            has_on = true;
        } else if keyword_at(bytes, i, "TO") {
            after_to = true;
        } else if after_to
            && (keyword_at(bytes, i, "IDENTIFIED") || keyword_at(bytes, i, "REQUIRE"))
        {
            return Some((Some(i), has_on));
        }
        i += 1;
    }
    Some((None, has_on))
}

fn parse_grant_auth_suffix(
    bytes: &[u8],
    start: usize,
    end: usize,
) -> Result<(Option<String>, Option<RequireClause>, bool)> {
    let mut i = start;
    let mut auth = None;
    let mut require = None;
    loop {
        i = skip_ws(bytes, i);
        if i >= end {
            break;
        }
        if keyword_at(bytes, i, "IDENTIFIED") {
            i = skip_ws(bytes, i + "IDENTIFIED".len());
            if !keyword_at(bytes, i, "BY") {
                return Err(Error::unsupported("IDENTIFIED without BY"));
            }
            i = skip_ws(bytes, i + "BY".len());
            if keyword_at(bytes, i, "PASSWORD") {
                i = skip_ws(bytes, i + "PASSWORD".len());
            }
            let (pwd, after) = read_quoted_or_ident(bytes, i);
            auth = Some(pwd);
            i = skip_ws(bytes, after);
            continue;
        }
        if keyword_at(bytes, i, "REQUIRE") {
            let (clause, after) = parse_require_clause(bytes, skip_ws(bytes, i + "REQUIRE".len()))?;
            require = Some(clause);
            i = skip_ws(bytes, after);
            continue;
        }
        break;
    }
    let mut with_grant = false;
    if keyword_at(bytes, i, "WITH") {
        let after_with = skip_ws(bytes, i + "WITH".len());
        if keyword_at(bytes, after_with, "GRANT") {
            let after_grant = skip_ws(bytes, after_with + "GRANT".len());
            if keyword_at(bytes, after_grant, "OPTION") {
                with_grant = true;
                i = skip_ws(bytes, after_grant + "OPTION".len());
            }
        }
    }
    if i < end && bytes[i] != b';' {
        return Err(unexpected_user_option(bytes, i));
    }
    Ok((auth, require, with_grant))
}

/// Whether the keyword at `i` is immediately preceded by the word `keyword`
/// (`SHOW CREATE …` must not be mistaken for `CREATE …`).
fn preceded_by_keyword(bytes: &[u8], i: usize, keyword: &str) -> bool {
    let mut j = i;
    while j > 0 && bytes[j - 1].is_ascii_whitespace() {
        j -= 1;
    }
    let kw = keyword.as_bytes();
    if j < kw.len() {
        return false;
    }
    let start = j - kw.len();
    bytes[start..j].eq_ignore_ascii_case(kw) && (start == 0 || !is_ident_byte(bytes[start - 1]))
}

/// Extract MySQL/TiDB stmts sqlparser lacks or mishandles: `DO`, `SET PASSWORD`,
/// `SHUTDOWN`, `ALTER DATABASE … CHARSET`, leftover allowlist ops (OPTIMIZE /
/// REPAIR / RENAME USER / BINLOG / CHANGE / ALTER INSTANCE / LOCK TABLES with
/// schema-qualified names / ADMIN CLEANUP).
/// End of the comment or quoted literal starting at `i`, or `None` when `i` is
/// ordinary SQL text.
///
/// The misc-statement scanner below looks for keywords anywhere in the text, so
/// it must not read them out of comments or literals: an
/// `explain select …; -- can't optimize, projection has column function`
/// comment used to dispatch to `parse_optimize_table` and fail with
/// `OPTIMIZE without TABLE`.
fn skip_comment_or_literal(bytes: &[u8], i: usize) -> Option<usize> {
    let end_of_line = |mut j: usize| {
        while j < bytes.len() && bytes[j] != b'\n' {
            j += 1;
        }
        j
    };
    match bytes[i] {
        b'#' => Some(end_of_line(i + 1)),
        b'-' if bytes.get(i + 1) == Some(&b'-')
            && bytes
                .get(i + 2)
                .is_none_or(|b| b.is_ascii_whitespace() || b.is_ascii_control()) =>
        {
            Some(end_of_line(i + 2))
        }
        b'/' if bytes.get(i + 1) == Some(&b'*') => {
            let mut j = i + 2;
            while j + 1 < bytes.len() && !(bytes[j] == b'*' && bytes[j + 1] == b'/') {
                j += 1;
            }
            Some((j + 2).min(bytes.len()))
        }
        b'\'' | b'"' | b'`' => {
            let quote = bytes[i];
            let mut j = i + 1;
            while j < bytes.len() {
                match bytes[j] {
                    b'\\' if quote != b'`' => j += 2,
                    b if b == quote => {
                        // `''` inside a string is an escaped quote.
                        if quote != b'`' && bytes.get(j + 1) == Some(&quote) {
                            j += 2;
                            continue;
                        }
                        return Some(j + 1);
                    }
                    _ => j += 1,
                }
            }
            Some(bytes.len())
        }
        _ => None,
    }
}

fn extract_misc_allowlist(sql: &str) -> Result<(String, Vec<Option<Statement>>)> {
    let bytes = sql.as_bytes();
    let mut out = String::new();
    let mut ops = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(next) = skip_comment_or_literal(bytes, i) {
            out.push_str(&sql[i..next]);
            i = next;
            continue;
        }
        if keyword_at(bytes, i, "DO") {
            let (stmt, end) = parse_do_stmt(bytes, i + "DO".len())?;
            out.push_str("SET NAMES '__sealdb_misc__'");
            ops.push(Some(stmt));
            i = end;
            continue;
        }
        if keyword_at(bytes, i, "SHUTDOWN") {
            out.push_str("SET NAMES '__sealdb_misc__'");
            ops.push(Some(Statement::Shutdown(ShutdownStmt)));
            i = skip_ws(bytes, i + "SHUTDOWN".len());
            continue;
        }
        if keyword_at(bytes, i, "TRACE") {
            let (stmt, end) = parse_trace_stmt(bytes, i + "TRACE".len())?;
            out.push_str("SET NAMES '__sealdb_misc__'");
            ops.push(Some(stmt));
            i = end;
            continue;
        }
        if keyword_at(bytes, i, "PLAN") {
            let after = skip_ws(bytes, i + "PLAN".len());
            if keyword_at(bytes, after, "REPLAYER") {
                let (stmt, end) = parse_plan_replayer_stmt(bytes, after + "REPLAYER".len())?;
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
        }
        if keyword_at(bytes, i, "BACKUP") || keyword_at(bytes, i, "RESTORE") {
            let (raw_sql, end) = capture_raw_stmt(bytes, i);
            out.push_str("SET NAMES '__sealdb_misc__'");
            ops.push(Some(Statement::BRIE(BRIEStmt { raw_sql })));
            i = end;
            continue;
        }
        if keyword_at(bytes, i, "IMPORT") {
            let after = skip_ws(bytes, i + "IMPORT".len());
            if keyword_at(bytes, after, "INTO") {
                let (raw_sql, end) = capture_raw_stmt(bytes, i);
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(Statement::ImportInto(ImportIntoStmt { raw_sql })));
                i = end;
                continue;
            }
        }
        if keyword_at(bytes, i, "SPLIT") {
            let (raw_sql, end) = capture_raw_stmt(bytes, i);
            out.push_str("SET NAMES '__sealdb_misc__'");
            ops.push(Some(Statement::SplitRegion(SplitRegionStmt { raw_sql })));
            i = end;
            continue;
        }
        if keyword_at(bytes, i, "DISTRIBUTE") {
            let (raw_sql, end) = capture_raw_stmt(bytes, i);
            out.push_str("SET NAMES '__sealdb_misc__'");
            ops.push(Some(Statement::DistributeTable(DistributeTableStmt {
                raw_sql,
            })));
            i = end;
            continue;
        }
        if keyword_at(bytes, i, "RECOMMEND") {
            let after = skip_ws(bytes, i + "RECOMMEND".len());
            if keyword_at(bytes, after, "INDEX") {
                let (raw_sql, end) = capture_raw_stmt(bytes, i);
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(Statement::RecommendIndex(RecommendIndexStmt {
                    raw_sql,
                })));
                i = end;
                continue;
            }
        }
        if keyword_at(bytes, i, "CALIBRATE") {
            let after = skip_ws(bytes, i + "CALIBRATE".len());
            if keyword_at(bytes, after, "RESOURCE") {
                let (raw_sql, end) = capture_raw_stmt(bytes, i);
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(Statement::CalibrateResource(CalibrateResourceStmt {
                    raw_sql,
                })));
                i = end;
                continue;
            }
        }
        if keyword_at(bytes, i, "FLASHBACK") {
            let (raw_sql, end) = capture_raw_stmt(bytes, i);
            let upper = raw_sql.to_ascii_uppercase();
            let stmt = if upper.contains(" TO TIMESTAMP") || upper.contains(" TO TSO") {
                Statement::FlashBackToTimestamp(FlashBackToTimestampStmt { raw_sql })
            } else if upper.contains("FLASHBACK DATABASE") || upper.contains("FLASHBACK SCHEMA") {
                Statement::FlashBackDatabase(FlashBackDatabaseStmt { raw_sql })
            } else {
                Statement::FlashBackTable(FlashBackTableStmt { raw_sql })
            };
            out.push_str("SET NAMES '__sealdb_misc__'");
            ops.push(Some(stmt));
            i = end;
            continue;
        }
        if keyword_at(bytes, i, "RECOVER") {
            let after = skip_ws(bytes, i + "RECOVER".len());
            if keyword_at(bytes, after, "TABLE") {
                let (raw_sql, end) = capture_raw_stmt(bytes, i);
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(Statement::RecoverTable(RecoverTableStmt { raw_sql })));
                i = end;
                continue;
            }
        }
        if keyword_at(bytes, i, "QUERY") {
            let after = skip_ws(bytes, i + "QUERY".len());
            if keyword_at(bytes, after, "WATCH") {
                let after_watch = skip_ws(bytes, after + "WATCH".len());
                let (raw_sql, end) = capture_raw_stmt(bytes, i);
                let stmt = if keyword_at(bytes, after_watch, "REMOVE") {
                    Statement::DropQueryWatch(DropQueryWatchStmt { raw_sql })
                } else {
                    Statement::AddQueryWatch(AddQueryWatchStmt { raw_sql })
                };
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
        }
        if keyword_at(bytes, i, "BINLOG") {
            let (stmt, end) = parse_binlog_stmt(bytes, i + "BINLOG".len())?;
            out.push_str("SET NAMES '__sealdb_misc__'");
            ops.push(Some(stmt));
            i = end;
            continue;
        }
        if keyword_at(bytes, i, "CHANGE") {
            let after = skip_ws(bytes, i + "CHANGE".len());
            // TiDB `CHANGE PUMP/DRAINER …` only — skip `ALTER TABLE … CHANGE COLUMN`.
            if keyword_at(bytes, after, "PUMP") || keyword_at(bytes, after, "DRAINER") {
                let (stmt, end) = parse_change_stmt(bytes, i + "CHANGE".len())?;
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
        }
        if keyword_at(bytes, i, "LOAD") {
            let after = skip_ws(bytes, i + "LOAD".len());
            if keyword_at(bytes, after, "STATS") {
                let j = skip_ws(bytes, after + "STATS".len());
                if j >= bytes.len() || (bytes[j] != b'\'' && bytes[j] != b'"') {
                    return Err(tidb_syntax_error_at(
                        sql,
                        j.min(sql.len().saturating_sub(1)),
                    ));
                }
                let (path, end) = read_sql_string(bytes, j)?;
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(Statement::LoadStats(LoadStatsStmt { path })));
                i = end;
                continue;
            }
        }
        if keyword_at(bytes, i, "LOCK") {
            let after = skip_ws(bytes, i + "LOCK".len());
            if keyword_at(bytes, after, "STATS") {
                let j = skip_ws(bytes, after + "STATS".len());
                let (tables, end) = parse_table_name_list(bytes, j)?;
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(Statement::LockStats(LockStatsStmt { tables })));
                i = end;
                continue;
            }
        }
        if keyword_at(bytes, i, "UNLOCK") {
            let after = skip_ws(bytes, i + "UNLOCK".len());
            if keyword_at(bytes, after, "STATS") {
                let j = skip_ws(bytes, after + "STATS".len());
                let (tables, end) = parse_table_name_list(bytes, j)?;
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(Statement::UnlockStats(UnlockStatsStmt { tables })));
                i = end;
                continue;
            }
        }
        if keyword_at(bytes, i, "OPTIMIZE") {
            let (stmt, end) = parse_optimize_table(bytes, i + "OPTIMIZE".len())?;
            out.push_str("SET NAMES '__sealdb_misc__'");
            ops.push(Some(stmt));
            i = end;
            continue;
        }
        if keyword_at(bytes, i, "REPAIR") {
            let (stmt, end) = parse_repair_table(bytes, i + "REPAIR".len())?;
            out.push_str("SET NAMES '__sealdb_misc__'");
            ops.push(Some(stmt));
            i = end;
            continue;
        }
        if keyword_at(bytes, i, "LOCK") {
            let after = skip_ws(bytes, i + "LOCK".len());
            if keyword_at(bytes, after, "TABLES") || keyword_at(bytes, after, "TABLE") {
                let kw = if keyword_at(bytes, after, "TABLES") {
                    "TABLES".len()
                } else {
                    "TABLE".len()
                };
                let (stmt, end) = parse_lock_tables(bytes, after + kw)?;
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
        }
        if keyword_at(bytes, i, "UNLOCK") {
            let after = skip_ws(bytes, i + "UNLOCK".len());
            if keyword_at(bytes, after, "TABLES") || keyword_at(bytes, after, "TABLE") {
                let kw = if keyword_at(bytes, after, "TABLES") {
                    "TABLES".len()
                } else {
                    "TABLE".len()
                };
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(Statement::CleanupTableLock(CleanupTableLockStmt {
                    tables: Vec::new(),
                })));
                i = skip_ws(bytes, after + kw);
                continue;
            }
        }
        if keyword_at(bytes, i, "ADMIN") {
            let after = skip_ws(bytes, i + "ADMIN".len());
            if keyword_at(bytes, after, "CLEANUP") {
                let (stmt, end) = parse_admin_cleanup_table_lock(bytes, after + "CLEANUP".len())?;
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
            if keyword_at(bytes, after, "RELOAD") {
                let after_reload = skip_ws(bytes, after + "RELOAD".len());
                if keyword_at(bytes, after_reload, "STATS_EXTENDED") {
                    out.push_str("SET NAMES '__sealdb_misc__'");
                    ops.push(Some(Statement::AdminReloadStatsExtended(
                        AdminReloadStatsExtendedStmt,
                    )));
                    i = skip_ws(bytes, after_reload + "STATS_EXTENDED".len());
                    continue;
                }
            }
        }
        // `ALTER TABLE t ADD|DROP STATS_EXTENDED …` — sqlparser has no extended
        // statistics clause, so the statement is captured here and lowered to a
        // dedicated node.
        if keyword_at(bytes, i, "ALTER") {
            let after_alter = skip_ws(bytes, i + "ALTER".len());
            if keyword_at(bytes, after_alter, "TABLE")
                && let Some((stmt, end)) =
                    try_parse_alter_stats_extended(bytes, after_alter + "TABLE".len())?
            {
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
        }
        if keyword_at(bytes, i, "SET") {
            if at_statement_start_skipping_comments(bytes, i)
                && let Some((stmt, end)) = parse_set_character_set(bytes, i + "SET".len())
            {
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
            let after = skip_ws(bytes, i + "SET".len());
            if keyword_at(bytes, after, "PASSWORD") {
                let (stmt, end) = parse_set_password(bytes, after + "PASSWORD".len())?;
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
            if keyword_at(bytes, after, "RESOURCE") {
                let after_res = skip_ws(bytes, after + "RESOURCE".len());
                if keyword_at(bytes, after_res, "GROUP") {
                    let (raw_sql, end) = capture_raw_stmt(bytes, i);
                    out.push_str("SET NAMES '__sealdb_misc__'");
                    ops.push(Some(Statement::SetResourceGroup(SetResourceGroupStmt {
                        raw_sql,
                    })));
                    i = end;
                    continue;
                }
            }
        }
        if keyword_at(bytes, i, "RENAME") {
            let after = skip_ws(bytes, i + "RENAME".len());
            if keyword_at(bytes, after, "USER") {
                let (stmt, end) = parse_rename_user(bytes, after + "USER".len())?;
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
        }
        if keyword_at(bytes, i, "CREATE") {
            let after = skip_ws(bytes, i + "CREATE".len());
            if keyword_at(bytes, after, "RESOURCE") {
                let after_res = skip_ws(bytes, after + "RESOURCE".len());
                if keyword_at(bytes, after_res, "GROUP") {
                    let (raw_sql, end) = capture_raw_stmt(bytes, i);
                    let (name, _) =
                        parse_resource_group_name(bytes, after_res + "GROUP".len(), true);
                    out.push_str("SET NAMES '__sealdb_misc__'");
                    ops.push(Some(Statement::CreateResourceGroup(
                        CreateResourceGroupStmt { name, raw_sql },
                    )));
                    i = end;
                    continue;
                }
            }
            if keyword_at(bytes, after, "PLACEMENT") {
                let after_pl = skip_ws(bytes, after + "PLACEMENT".len());
                if keyword_at(bytes, after_pl, "POLICY") {
                    let (raw_sql, end) = capture_raw_stmt(bytes, i);
                    out.push_str("SET NAMES '__sealdb_misc__'");
                    ops.push(Some(Statement::CreatePlacementPolicy(
                        CreatePlacementPolicyStmt { raw_sql },
                    )));
                    i = end;
                    continue;
                }
            }
        }
        if keyword_at(bytes, i, "DROP") {
            let after = skip_ws(bytes, i + "DROP".len());
            if keyword_at(bytes, after, "STATS") || keyword_at(bytes, after, "STATISTICS") {
                let kw_len = if keyword_at(bytes, after, "STATS") {
                    "STATS".len()
                } else {
                    "STATISTICS".len()
                };
                let (tables, end) = parse_table_name_list(bytes, after + kw_len)?;
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(Statement::DropStats(DropStatsStmt { tables })));
                i = end;
                continue;
            }
            if keyword_at(bytes, after, "PLACEMENT") {
                let after_pl = skip_ws(bytes, after + "PLACEMENT".len());
                if keyword_at(bytes, after_pl, "POLICY") {
                    let (raw_sql, end) = capture_raw_stmt(bytes, i);
                    out.push_str("SET NAMES '__sealdb_misc__'");
                    ops.push(Some(Statement::DropPlacementPolicy(
                        DropPlacementPolicyStmt { raw_sql },
                    )));
                    i = end;
                    continue;
                }
            }
            if keyword_at(bytes, after, "RESOURCE") {
                let after_res = skip_ws(bytes, after + "RESOURCE".len());
                if keyword_at(bytes, after_res, "GROUP") {
                    let (raw_sql, end) = capture_raw_stmt(bytes, i);
                    let mut pos = after_res + "GROUP".len();
                    let mut if_exists = false;
                    if keyword_at(bytes, skip_ws(bytes, pos), "IF") {
                        let after_if = skip_ws(bytes, skip_ws(bytes, pos) + "IF".len());
                        if keyword_at(bytes, after_if, "EXISTS") {
                            if_exists = true;
                            pos = after_if + "EXISTS".len();
                        }
                    }
                    let (name, _) = parse_resource_group_name(bytes, pos, false);
                    out.push_str("SET NAMES '__sealdb_misc__'");
                    ops.push(Some(Statement::DropResourceGroup(DropResourceGroupStmt {
                        name,
                        if_exists,
                        raw_sql,
                    })));
                    i = end;
                    continue;
                }
            }
        }
        if keyword_at(bytes, i, "ALTER") {
            let after = skip_ws(bytes, i + "ALTER".len());
            if keyword_at(bytes, after, "RESOURCE") {
                let after_res = skip_ws(bytes, after + "RESOURCE".len());
                if keyword_at(bytes, after_res, "GROUP") {
                    let (raw_sql, end) = capture_raw_stmt(bytes, i);
                    let (name, _) =
                        parse_resource_group_name(bytes, after_res + "GROUP".len(), false);
                    out.push_str("SET NAMES '__sealdb_misc__'");
                    ops.push(Some(Statement::AlterResourceGroup(
                        AlterResourceGroupStmt { name, raw_sql },
                    )));
                    i = end;
                    continue;
                }
            }
            if keyword_at(bytes, after, "PLACEMENT") {
                let after_pl = skip_ws(bytes, after + "PLACEMENT".len());
                if keyword_at(bytes, after_pl, "POLICY") {
                    let (raw_sql, end) = capture_raw_stmt(bytes, i);
                    out.push_str("SET NAMES '__sealdb_misc__'");
                    ops.push(Some(Statement::AlterPlacementPolicy(
                        AlterPlacementPolicyStmt { raw_sql },
                    )));
                    i = end;
                    continue;
                }
            }
            if keyword_at(bytes, after, "DATABASE") || keyword_at(bytes, after, "SCHEMA") {
                let kw_len = if keyword_at(bytes, after, "DATABASE") {
                    "DATABASE".len()
                } else {
                    "SCHEMA".len()
                };
                let (stmt, end) = parse_alter_database(bytes, after + kw_len)?;
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
            if keyword_at(bytes, after, "INSTANCE") {
                let (stmt, end) = parse_alter_instance(bytes, after + "INSTANCE".len())?;
                out.push_str("SET NAMES '__sealdb_misc__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
            if keyword_at(bytes, after, "TABLE") {
                let end = skip_stmt_tail(bytes, i);
                if stmt_contains_keyword(&bytes[i..end], "COMPACT") {
                    let raw_sql = String::from_utf8_lossy(&bytes[i..end]).trim().to_string();
                    let (table, _) = parse_table_name(bytes, after + "TABLE".len())?;
                    let partitions = compact_partition_names(&raw_sql);
                    out.push_str("SET NAMES '__sealdb_misc__'");
                    ops.push(Some(Statement::CompactTable(CompactTableStmt {
                        table,
                        partitions,
                        raw_sql,
                    })));
                    i = end;
                    continue;
                }
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    Ok((out, ops))
}

/// Partition names of `ALTER TABLE t COMPACT PARTITION (p1, p2)` (TiDB also
/// accepts the list without parentheses). Empty when the whole table is named.
fn compact_partition_names(raw_sql: &str) -> Vec<String> {
    let upper = raw_sql.to_ascii_uppercase();
    let Some(pos) = upper.find("PARTITION") else {
        return Vec::new();
    };
    let rest = &raw_sql[pos + "PARTITION".len()..];
    // A `TIFLASH REPLICA` clause after the list is not a partition name.
    let rest = match rest.to_ascii_uppercase().find("TIFLASH") {
        Some(cut) => &rest[..cut],
        None => rest,
    };
    rest.trim()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .split(',')
        .map(|name| name.trim().trim_matches('`').to_string())
        .filter(|name| !name.is_empty())
        .collect()
}

fn stmt_end(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' | b'`' => {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            }
            b';' => return i,
            _ => i += 1,
        }
    }
    i
}

fn parse_do_stmt(bytes: &[u8], mut i: usize) -> Result<(Statement, usize)> {
    i = skip_ws(bytes, i);
    let end = stmt_end(bytes, i);
    let expr_sql = String::from_utf8_lossy(&bytes[i..end]).trim().to_string();
    if expr_sql.is_empty() {
        return Err(Error::unsupported("DO without expressions"));
    }
    let select_sql = format!("SELECT {expr_sql}");
    let parsed = Parser::parse_sql(&dialect(), &select_sql).map_err(|e| {
        Error::new(
            ERR_PARSE_ERROR,
            format!("You have an error in your SQL syntax: {e}"),
        )
    })?;
    let first = parsed
        .first()
        .ok_or_else(|| Error::unsupported("DO without expressions"))?;
    let ctx = ParseContext::new();
    let lowered = lower_statement(first, &ctx)?;
    let exprs = match lowered {
        Statement::Select(select) => select.fields.into_iter().map(|f| f.expr).collect(),
        other => {
            return Err(Error::unsupported(format!("DO body {}", other.stmt_type())));
        }
    };
    Ok((Statement::Do(DoStmt { exprs }), end))
}

fn parse_set_password(bytes: &[u8], mut i: usize) -> Result<(Statement, usize)> {
    i = skip_ws(bytes, i);
    let mut user = None;
    if keyword_at(bytes, i, "FOR") {
        i = skip_ws(bytes, i + "FOR".len());
        let (ident, after) = read_user_identity(bytes, i)?;
        user = Some(ident);
        i = skip_ws(bytes, after);
    }
    if i >= bytes.len() || bytes[i] != b'=' {
        return Err(Error::unsupported("SET PASSWORD without ="));
    }
    i = skip_ws(bytes, i + 1);
    let (password, after) = read_quoted_or_ident(bytes, i);
    Ok((
        Statement::SetPwd(SetPwdStmt { user, password }),
        skip_ws(bytes, after),
    ))
}

fn parse_binlog_stmt(bytes: &[u8], mut i: usize) -> Result<(Statement, usize)> {
    i = skip_ws(bytes, i);
    let (payload, after) = read_quoted_or_ident(bytes, i);
    Ok((
        Statement::Binlog(BinlogStmt { payload }),
        skip_ws(bytes, after),
    ))
}

fn capture_raw_stmt(bytes: &[u8], start: usize) -> (String, usize) {
    let end = skip_stmt_tail(bytes, start);
    let raw_sql = String::from_utf8_lossy(&bytes[start..end])
        .trim()
        .to_string();
    (raw_sql, end)
}

/// Strip MySQL `WITH [CASCADED|LOCAL] CHECK OPTION` from CREATE VIEW and
/// return one optional option per CREATE VIEW (consumed when lowering).
fn extract_view_check_option(sql: &str) -> (String, Vec<Option<String>>) {
    let bytes = sql.as_bytes();
    let mut out = String::new();
    let mut opts = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "CREATE") {
            let create_start = i;
            let after_create = skip_ws(bytes, i + "CREATE".len());
            let mut k = after_create;
            if keyword_at(bytes, k, "OR") {
                let after_or = skip_ws(bytes, k + "OR".len());
                if keyword_at(bytes, after_or, "REPLACE") {
                    k = skip_ws(bytes, after_or + "REPLACE".len());
                }
            }
            let mut view_at = None;
            while k < bytes.len() && bytes[k] != b';' {
                if keyword_at(bytes, k, "VIEW") {
                    view_at = Some(k);
                    break;
                }
                k += 1;
            }
            if view_at.is_some() {
                let stmt_end = skip_stmt_tail(bytes, create_start);
                let (stripped, opt) = strip_view_check_option(&bytes[create_start..stmt_end]);
                opts.push(opt);
                out.push_str(&stripped);
                i = stmt_end;
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, opts)
}

fn strip_view_check_option(stmt: &[u8]) -> (String, Option<String>) {
    let trimmed = String::from_utf8_lossy(stmt).trim_end().to_string();
    let upper = trimmed.to_ascii_uppercase();
    for (suffix, opt) in [
        ("WITH CASCADED CHECK OPTION", "CASCADED"),
        ("WITH LOCAL CHECK OPTION", "LOCAL"),
        ("WITH CHECK OPTION", "CASCADED"),
    ] {
        if upper.ends_with(suffix) {
            let cut = trimmed.len().saturating_sub(suffix.len());
            return (trimmed[..cut].trim_end().to_string(), Some(opt.to_string()));
        }
    }
    (trimmed, None)
}

fn stmt_contains_keyword(bytes: &[u8], keyword: &str) -> bool {
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, keyword) {
            return true;
        }
        // Skip string / ident literals so embedded text does not false-match.
        if bytes[i] == b'\'' || bytes[i] == b'"' || bytes[i] == b'`' {
            let q = bytes[i];
            i += 1;
            while i < bytes.len() && bytes[i] != q {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    false
}

/// Advance past one statement body (quotes / parens aware) up to `;` or EOF.
fn skip_stmt_tail(bytes: &[u8], mut i: usize) -> usize {
    let mut depth = 0i32;
    let mut in_sq = false;
    let mut in_dq = false;
    let mut in_bt = false;
    while i < bytes.len() {
        let c = bytes[i];
        if in_sq {
            if c == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_sq = false;
            } else if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_dq {
            if c == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    i += 2;
                    continue;
                }
                in_dq = false;
            } else if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_bt {
            if c == b'`' {
                in_bt = false;
            }
            i += 1;
            continue;
        }
        match c {
            b'\'' => in_sq = true,
            b'"' => in_dq = true,
            b'`' => in_bt = true,
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b';' if depth == 0 => return i,
            _ => {}
        }
        i += 1;
    }
    i
}

fn parse_trace_stmt(bytes: &[u8], mut i: usize) -> Result<(Statement, usize)> {
    i = skip_ws(bytes, i);
    let mut format = "row".to_string();
    let mut trace_plan = false;
    let mut target = String::new();
    if keyword_at(bytes, i, "PLAN") {
        trace_plan = true;
        i = skip_ws(bytes, i + "PLAN".len());
        if keyword_at(bytes, i, "TARGET") {
            i = skip_ws(bytes, i + "TARGET".len());
            if i < bytes.len() && bytes[i] == b'=' {
                i = skip_ws(bytes, i + 1);
            }
            let (parsed, after) = read_quoted_or_ident(bytes, i);
            target = parsed;
            i = skip_ws(bytes, after);
        }
    }
    if keyword_at(bytes, i, "FORMAT") {
        i = skip_ws(bytes, i + "FORMAT".len());
        if i < bytes.len() && bytes[i] == b'=' {
            i = skip_ws(bytes, i + 1);
        }
        let (fmt, after) = read_quoted_or_ident(bytes, i);
        format = fmt;
        i = skip_ws(bytes, after);
    }
    let end = skip_stmt_tail(bytes, i);
    let stmt_sql = String::from_utf8_lossy(&bytes[i..end]).trim().to_string();
    if stmt_sql.is_empty() {
        return Err(Error::unsupported("TRACE without statement"));
    }
    Ok((
        Statement::Trace(TraceStmt {
            format,
            trace_plan,
            target,
            stmt_sql,
        }),
        end,
    ))
}

fn parse_plan_replayer_stmt(bytes: &[u8], mut i: usize) -> Result<(Statement, usize)> {
    i = skip_ws(bytes, i);
    if keyword_at(bytes, i, "LOAD") {
        i = skip_ws(bytes, i + "LOAD".len());
        let (file, after) = read_sql_string(bytes, i)?;
        return Ok((
            Statement::PlanReplayer(PlanReplayerStmt {
                load: true,
                capture: false,
                remove: false,
                analyze: false,
                file,
                sql_digest: String::new(),
                plan_digest: String::new(),
                stmt_sql: String::new(),
            }),
            skip_ws(bytes, after),
        ));
    }
    if keyword_at(bytes, i, "CAPTURE") {
        i = skip_ws(bytes, i + "CAPTURE".len());
        let mut remove = false;
        if keyword_at(bytes, i, "REMOVE") {
            remove = true;
            i = skip_ws(bytes, i + "REMOVE".len());
        }
        let (sql_digest, after_sql) = read_sql_string(bytes, i)?;
        i = skip_ws(bytes, after_sql);
        let (plan_digest, after_plan) = read_sql_string(bytes, i)?;
        return Ok((
            Statement::PlanReplayer(PlanReplayerStmt {
                load: false,
                capture: true,
                remove,
                analyze: false,
                file: String::new(),
                sql_digest,
                plan_digest,
                stmt_sql: String::new(),
            }),
            skip_ws(bytes, after_plan),
        ));
    }
    // DUMP [EXPLAIN] [ANALYZE] … | DUMP EXPLAIN ANALYZE 'file'
    let mut analyze = false;
    if keyword_at(bytes, i, "DUMP") {
        i = skip_ws(bytes, i + "DUMP".len());
    }
    if keyword_at(bytes, i, "EXPLAIN") {
        i = skip_ws(bytes, i + "EXPLAIN".len());
    }
    if keyword_at(bytes, i, "ANALYZE") {
        analyze = true;
        i = skip_ws(bytes, i + "ANALYZE".len());
    }
    i = skip_ws(bytes, i);
    if i < bytes.len() && (bytes[i] == b'\'' || bytes[i] == b'"') {
        let (file, after) = read_sql_string(bytes, i)?;
        return Ok((
            Statement::PlanReplayer(PlanReplayerStmt {
                load: false,
                capture: false,
                remove: false,
                analyze,
                file,
                sql_digest: String::new(),
                plan_digest: String::new(),
                stmt_sql: String::new(),
            }),
            skip_ws(bytes, after),
        ));
    }
    let end = skip_stmt_tail(bytes, i);
    let stmt_sql = String::from_utf8_lossy(&bytes[i..end]).trim().to_string();
    Ok((
        Statement::PlanReplayer(PlanReplayerStmt {
            load: false,
            capture: false,
            remove: false,
            analyze,
            file: String::new(),
            sql_digest: String::new(),
            plan_digest: String::new(),
            stmt_sql,
        }),
        end,
    ))
}

fn parse_change_stmt(bytes: &[u8], mut i: usize) -> Result<(Statement, usize)> {
    i = skip_ws(bytes, i);
    let (node_type, after_type) = read_quoted_or_ident(bytes, i);
    if node_type.is_empty() {
        return Err(Error::unsupported("CHANGE without node type"));
    }
    i = skip_ws(bytes, after_type);
    if !keyword_at(bytes, i, "TO") {
        return Err(Error::unsupported("CHANGE without TO"));
    }
    i = skip_ws(bytes, i + "TO".len());
    if !keyword_at(bytes, i, "NODE_STATE") {
        return Err(Error::unsupported("CHANGE without NODE_STATE"));
    }
    i = skip_ws(bytes, i + "NODE_STATE".len());
    if i < bytes.len() && bytes[i] == b'=' {
        i = skip_ws(bytes, i + 1);
    }
    let (state, after_state) = read_quoted_or_ident(bytes, i);
    i = skip_ws(bytes, after_state);
    if !keyword_at(bytes, i, "FOR") {
        return Err(Error::unsupported("CHANGE without FOR NODE_ID"));
    }
    i = skip_ws(bytes, i + "FOR".len());
    if !keyword_at(bytes, i, "NODE_ID") {
        return Err(Error::unsupported("CHANGE without NODE_ID"));
    }
    i = skip_ws(bytes, i + "NODE_ID".len());
    let (node_id, after_id) = read_quoted_or_ident(bytes, i);
    Ok((
        Statement::Change(ChangeStmt {
            node_type,
            state,
            node_id,
        }),
        skip_ws(bytes, after_id),
    ))
}

fn parse_optimize_table(bytes: &[u8], mut i: usize) -> Result<(Statement, usize)> {
    i = skip_ws(bytes, i);
    if keyword_at(bytes, i, "NO_WRITE_TO_BINLOG") || keyword_at(bytes, i, "LOCAL") {
        let kw = if keyword_at(bytes, i, "LOCAL") {
            "LOCAL".len()
        } else {
            "NO_WRITE_TO_BINLOG".len()
        };
        i = skip_ws(bytes, i + kw);
    }
    if !keyword_at(bytes, i, "TABLE") {
        return Err(Error::unsupported("OPTIMIZE without TABLE"));
    }
    i = skip_ws(bytes, i + "TABLE".len());
    let (tables, end) = parse_table_name_list(bytes, i)?;
    Ok((Statement::OptimizeTable(OptimizeTableStmt { tables }), end))
}

fn parse_repair_table(bytes: &[u8], mut i: usize) -> Result<(Statement, usize)> {
    i = skip_ws(bytes, i);
    if keyword_at(bytes, i, "NO_WRITE_TO_BINLOG") || keyword_at(bytes, i, "LOCAL") {
        let kw = if keyword_at(bytes, i, "LOCAL") {
            "LOCAL".len()
        } else {
            "NO_WRITE_TO_BINLOG".len()
        };
        i = skip_ws(bytes, i + kw);
    }
    if !keyword_at(bytes, i, "TABLE") {
        return Err(Error::unsupported("REPAIR without TABLE"));
    }
    i = skip_ws(bytes, i + "TABLE".len());
    let (tables, end) = parse_table_name_list(bytes, i)?;
    Ok((Statement::RepairTable(RepairTableStmt { tables }), end))
}

fn parse_lock_tables(bytes: &[u8], mut i: usize) -> Result<(Statement, usize)> {
    let mut table_locks = Vec::new();
    loop {
        i = skip_ws(bytes, i);
        let (table, after_table) = parse_table_name(bytes, i)?;
        i = skip_ws(bytes, after_table);
        // Optional AS alias.
        if keyword_at(bytes, i, "AS") {
            i = skip_ws(bytes, i + "AS".len());
            let (_alias, after_alias) = read_quoted_or_ident(bytes, i);
            i = skip_ws(bytes, after_alias);
        } else if i < bytes.len()
            && is_ident_byte(bytes[i])
            && !keyword_at(bytes, i, "READ")
            && !keyword_at(bytes, i, "WRITE")
            && !keyword_at(bytes, i, "LOW_PRIORITY")
        {
            let (_alias, after_alias) = read_quoted_or_ident(bytes, i);
            i = skip_ws(bytes, after_alias);
        }
        let lock_type = if keyword_at(bytes, i, "READ") {
            i = skip_ws(bytes, i + "READ".len());
            if keyword_at(bytes, i, "LOCAL") {
                i = skip_ws(bytes, i + "LOCAL".len());
            }
            TableLockType::Read
        } else if keyword_at(bytes, i, "LOW_PRIORITY") {
            i = skip_ws(bytes, i + "LOW_PRIORITY".len());
            if !keyword_at(bytes, i, "WRITE") {
                return Err(Error::unsupported("LOCK TABLES LOW_PRIORITY without WRITE"));
            }
            i = skip_ws(bytes, i + "WRITE".len());
            TableLockType::Write
        } else if keyword_at(bytes, i, "WRITE") {
            i = skip_ws(bytes, i + "WRITE".len());
            TableLockType::Write
        } else {
            return Err(Error::unsupported("LOCK TABLES without READ/WRITE"));
        };
        table_locks.push(TableLockItem { table, lock_type });
        i = skip_ws(bytes, i);
        if i < bytes.len() && bytes[i] == b',' {
            i += 1;
            continue;
        }
        break;
    }
    Ok((Statement::LockTables(LockTablesStmt { table_locks }), i))
}

fn parse_admin_cleanup_table_lock(bytes: &[u8], mut i: usize) -> Result<(Statement, usize)> {
    i = skip_ws(bytes, i);
    if !keyword_at(bytes, i, "TABLE") {
        return Err(Error::unsupported("ADMIN CLEANUP without TABLE"));
    }
    i = skip_ws(bytes, i + "TABLE".len());
    if !keyword_at(bytes, i, "LOCK") {
        return Err(Error::unsupported("ADMIN CLEANUP TABLE without LOCK"));
    }
    i = skip_ws(bytes, i + "LOCK".len());
    let (tables, end) = parse_table_name_list(bytes, i)?;
    Ok((
        Statement::CleanupTableLock(CleanupTableLockStmt { tables }),
        end,
    ))
}

/// `ALTER TABLE t ADD STATS_EXTENDED n correlation(a, b)` /
/// `ALTER TABLE t DROP STATS_EXTENDED n`. Returns `None` when the statement is
/// an ordinary `ALTER TABLE` so the regular lowering still handles it.
fn try_parse_alter_stats_extended(
    bytes: &[u8],
    mut i: usize,
) -> Result<Option<(Statement, usize)>> {
    i = skip_ws(bytes, i);
    if keyword_at(bytes, i, "IF") {
        let after_if = skip_ws(bytes, i + "IF".len());
        if keyword_at(bytes, after_if, "EXISTS") {
            i = skip_ws(bytes, after_if + "EXISTS".len());
        }
    }
    let (table, after_table) = parse_table_name(bytes, i)?;
    // Scan the clause list at paren depth 0 for `STATS_EXTENDED`; remember the
    // keyword in front of it to tell ADD from DROP.
    let mut j = after_table;
    let mut prev_word = String::new();
    while j < bytes.len() {
        let b = bytes[j];
        if b == b';' {
            return Ok(None);
        }
        if b == b'\'' || b == b'"' || b == b'`' {
            let quote = b;
            j += 1;
            while j < bytes.len() && bytes[j] != quote {
                j += 1;
            }
            j += 1;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = j;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
            let word = String::from_utf8_lossy(&bytes[start..j]).to_ascii_uppercase();
            if word == "STATS_EXTENDED" {
                if prev_word == "ADD" {
                    let (name, after_name) = read_ident(bytes, skip_ws(bytes, j));
                    let after_name = skip_ws(bytes, after_name);
                    if !keyword_at(bytes, after_name, "correlation") {
                        return Ok(None);
                    }
                    let mut k = skip_ws(bytes, after_name + "correlation".len());
                    if bytes.get(k) != Some(&b'(') {
                        return Ok(None);
                    }
                    k += 1;
                    let mut columns = Vec::new();
                    loop {
                        k = skip_ws(bytes, k);
                        let (column, after_column) = read_ident(bytes, k);
                        if column.is_empty() {
                            break;
                        }
                        columns.push(column);
                        k = skip_ws(bytes, after_column);
                        if bytes.get(k) == Some(&b',') {
                            k += 1;
                            continue;
                        }
                        break;
                    }
                    if bytes.get(k) != Some(&b')') {
                        return Ok(None);
                    }
                    k += 1;
                    let end = skip_to_stmt_end(bytes, k);
                    return Ok(Some((
                        Statement::AddStatsExtended(AddStatsExtendedStmt {
                            table,
                            name,
                            columns,
                        }),
                        end,
                    )));
                }
                if prev_word == "DROP" {
                    let (name, after_name) = read_ident(bytes, skip_ws(bytes, j));
                    let end = skip_to_stmt_end(bytes, after_name);
                    return Ok(Some((
                        Statement::DropStatsExtended(DropStatsExtendedStmt { table, name }),
                        end,
                    )));
                }
                return Ok(None);
            }
            prev_word = word;
            continue;
        }
        j += 1;
    }
    Ok(None)
}

/// Position of the `;` (or EOF) ending the current statement, ignoring
/// semicolons inside quotes or parens.
fn skip_to_stmt_end(bytes: &[u8], mut i: usize) -> usize {
    let mut depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' | b'`' => {
                let quote = bytes[i];
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
            }
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b';' if depth == 0 => return i,
            _ => {}
        }
        i += 1;
    }
    i
}

fn parse_rename_user(bytes: &[u8], mut i: usize) -> Result<(Statement, usize)> {
    let mut user_to_users = Vec::new();
    loop {
        i = skip_ws(bytes, i);
        let (old_user, after_old) = read_user_identity(bytes, i)?;
        i = skip_ws(bytes, after_old);
        if !keyword_at(bytes, i, "TO") {
            return Err(Error::unsupported("RENAME USER without TO"));
        }
        i = skip_ws(bytes, i + "TO".len());
        let (new_user, after_new) = read_user_identity(bytes, i)?;
        user_to_users.push(UserToUser { old_user, new_user });
        i = skip_ws(bytes, after_new);
        if i < bytes.len() && bytes[i] == b',' {
            i += 1;
            continue;
        }
        break;
    }
    Ok((Statement::RenameUser(RenameUserStmt { user_to_users }), i))
}

fn parse_alter_instance(bytes: &[u8], mut i: usize) -> Result<(Statement, usize)> {
    i = skip_ws(bytes, i);
    let mut reload_tls = false;
    let mut no_rollback_on_error = false;
    while i < bytes.len() && bytes[i] != b';' {
        i = skip_ws(bytes, i);
        if i >= bytes.len() || bytes[i] == b';' {
            break;
        }
        if keyword_at(bytes, i, "RELOAD") {
            i = skip_ws(bytes, i + "RELOAD".len());
            if !keyword_at(bytes, i, "TLS") {
                return Err(Error::unsupported("ALTER INSTANCE RELOAD without TLS"));
            }
            i = skip_ws(bytes, i + "TLS".len());
            reload_tls = true;
            continue;
        }
        if keyword_at(bytes, i, "NO") {
            i = skip_ws(bytes, i + "NO".len());
            if !keyword_at(bytes, i, "ROLLBACK") {
                return Err(Error::unsupported("ALTER INSTANCE NO without ROLLBACK"));
            }
            i = skip_ws(bytes, i + "ROLLBACK".len());
            if !keyword_at(bytes, i, "ON") {
                return Err(Error::unsupported("ALTER INSTANCE NO ROLLBACK without ON"));
            }
            i = skip_ws(bytes, i + "ON".len());
            if !keyword_at(bytes, i, "ERROR") {
                return Err(Error::unsupported(
                    "ALTER INSTANCE NO ROLLBACK ON without ERROR",
                ));
            }
            i = skip_ws(bytes, i + "ERROR".len());
            no_rollback_on_error = true;
            continue;
        }
        break;
    }
    if !reload_tls {
        return Err(Error::unsupported("ALTER INSTANCE without RELOAD TLS"));
    }
    Ok((
        Statement::AlterInstance(AlterInstanceStmt {
            reload_tls,
            no_rollback_on_error,
        }),
        i,
    ))
}

fn parse_table_name(bytes: &[u8], mut i: usize) -> Result<(TableName, usize)> {
    i = skip_ws(bytes, i);
    let (first, after_first) = read_quoted_or_ident(bytes, i);
    if first.is_empty() {
        return Err(Error::new(ERR_PARSE_ERROR, "missing table name"));
    }
    let mut j = skip_ws(bytes, after_first);
    if j < bytes.len() && bytes[j] == b'.' {
        j = skip_ws(bytes, j + 1);
        let (second, after_second) = read_quoted_or_ident(bytes, j);
        if second.is_empty() {
            return Err(Error::new(ERR_PARSE_ERROR, "missing table name after ."));
        }
        return Ok((TableName::new(Some(first), second), after_second));
    }
    Ok((TableName::new(None, first), after_first))
}

fn parse_table_name_list(bytes: &[u8], mut i: usize) -> Result<(Vec<TableName>, usize)> {
    let mut tables = Vec::new();
    loop {
        let (table, after) = parse_table_name(bytes, i)?;
        tables.push(table);
        i = skip_ws(bytes, after);
        if i < bytes.len() && bytes[i] == b',' {
            i += 1;
            continue;
        }
        break;
    }
    Ok((tables, i))
}

/// Parse the `[(lo, hi), …]` handle ranges of `ADMIN CHECK INDEX <t> <idx>`.
/// TiDB treats each range as half-open `[lo, hi)` over the row handle.
fn parse_handle_ranges(bytes: &[u8], i: usize) -> (Vec<(i64, i64)>, usize) {
    fn number(bytes: &[u8], mut i: usize) -> Option<(i64, usize)> {
        i = skip_ws(bytes, i);
        let start = i;
        if i < bytes.len() && (bytes[i] == b'-' || bytes[i] == b'+') {
            i += 1;
        }
        let digits = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == digits {
            return None;
        }
        let text = std::str::from_utf8(&bytes[start..i]).ok()?;
        Some((text.parse().ok()?, i))
    }
    let mut ranges = Vec::new();
    let mut j = skip_ws(bytes, i);
    while j < bytes.len() && bytes[j] == b'(' {
        let Some((lo, after_lo)) = number(bytes, j + 1) else {
            break;
        };
        let after_lo = skip_ws(bytes, after_lo);
        if after_lo >= bytes.len() || bytes[after_lo] != b',' {
            break;
        }
        let Some((hi, after_hi)) = number(bytes, after_lo + 1) else {
            break;
        };
        let after_hi = skip_ws(bytes, after_hi);
        if after_hi >= bytes.len() || bytes[after_hi] != b')' {
            break;
        }
        ranges.push((lo, hi));
        j = skip_ws(bytes, after_hi + 1);
        if j < bytes.len() && bytes[j] == b',' {
            j = skip_ws(bytes, j + 1);
        }
    }
    (ranges, j)
}

fn parse_alter_database(bytes: &[u8], mut i: usize) -> Result<(Statement, usize)> {
    i = skip_ws(bytes, i);
    let end = stmt_end(bytes, i);
    let mut name = String::new();
    // Optional db name before CHARACTER/COLLATE.
    if i < end
        && !keyword_at(bytes, i, "CHARACTER")
        && !keyword_at(bytes, i, "CHARSET")
        && !keyword_at(bytes, i, "COLLATE")
        && !keyword_at(bytes, i, "DEFAULT")
    {
        let (ident, after) = read_quoted_or_ident(bytes, i);
        name = ident;
        i = skip_ws(bytes, after);
    }
    let mut charset = None;
    let mut collate = None;
    let mut placement_policy = None;
    let mut tiflash_replica_options = 0usize;
    while i < end {
        i = skip_ws(bytes, i);
        if i >= end {
            break;
        }
        if keyword_at(bytes, i, "DEFAULT") {
            i = skip_ws(bytes, i + "DEFAULT".len());
            continue;
        }
        // `PLACEMENT POLICY [=] <name>|DEFAULT` (schema default placement).
        if keyword_at(bytes, i, "PLACEMENT") {
            let after_pl = skip_ws(bytes, i + "PLACEMENT".len());
            if !keyword_at(bytes, after_pl, "POLICY") {
                return Err(Error::unsupported(
                    "ALTER DATABASE PLACEMENT without POLICY",
                ));
            }
            let mut j = skip_ws(bytes, after_pl + "POLICY".len());
            if j < end && bytes[j] == b'=' {
                j = skip_ws(bytes, j + 1);
            }
            let (value, after) = if j < end && matches!(bytes[j], b'\'' | b'"') {
                read_sql_string(bytes, j)?
            } else {
                read_quoted_or_ident(bytes, j)
            };
            placement_policy = Some(value);
            i = after;
            continue;
        }
        if keyword_at(bytes, i, "CHARACTER") {
            i = skip_ws(bytes, i + "CHARACTER".len());
            if !keyword_at(bytes, i, "SET") {
                return Err(Error::unsupported("ALTER DATABASE CHARACTER without SET"));
            }
            i = skip_ws(bytes, i + "SET".len());
            if i < end && bytes[i] == b'=' {
                i = skip_ws(bytes, i + 1);
            }
            let (cs, after) = read_quoted_or_ident(bytes, i);
            charset = Some(cs);
            i = after;
            continue;
        }
        if keyword_at(bytes, i, "CHARSET") {
            i = skip_ws(bytes, i + "CHARSET".len());
            if i < end && bytes[i] == b'=' {
                i = skip_ws(bytes, i + 1);
            }
            let (cs, after) = read_quoted_or_ident(bytes, i);
            charset = Some(cs);
            i = after;
            continue;
        }
        if keyword_at(bytes, i, "COLLATE") {
            i = skip_ws(bytes, i + "COLLATE".len());
            if i < end && bytes[i] == b'=' {
                i = skip_ws(bytes, i + 1);
            }
            let (coll, after) = read_quoted_or_ident(bytes, i);
            collate = Some(coll);
            i = after;
            continue;
        }
        // TiDB parses each `SET TIFLASH REPLICA n [LOCATION LABELS …]` as a
        // separate database option and rejects more than one in one ALTER.
        if keyword_at(bytes, i, "SET") {
            let after_set = skip_ws(bytes, i + "SET".len());
            if keyword_at(bytes, after_set, "TIFLASH") {
                let after_tiflash = skip_ws(bytes, after_set + "TIFLASH".len());
                if keyword_at(bytes, after_tiflash, "REPLICA") {
                    tiflash_replica_options += 1;
                    if tiflash_replica_options > 1 {
                        return Err(Error::new(
                            8200,
                            "Unsupported multi schema change for set tiflash replica",
                        ));
                    }
                    let mut j = skip_ws(bytes, after_tiflash + "REPLICA".len());
                    while j < end && bytes[j].is_ascii_digit() {
                        j += 1;
                    }
                    j = skip_ws(bytes, j);
                    if keyword_at(bytes, j, "LOCATION") {
                        j = skip_ws(bytes, j + "LOCATION".len());
                        if keyword_at(bytes, j, "LABELS") {
                            j = skip_ws(bytes, j + "LABELS".len());
                            loop {
                                if j < end && matches!(bytes[j], b'\'' | b'"') {
                                    let (_, after) = read_sql_string(bytes, j)?;
                                    j = skip_ws(bytes, after);
                                    if j < end && bytes[j] == b',' {
                                        j = skip_ws(bytes, j + 1);
                                        continue;
                                    }
                                }
                                break;
                            }
                        }
                    }
                    i = j;
                    continue;
                }
            }
        }
        return Err(Error::unsupported("ALTER DATABASE option"));
    }
    if charset.is_none() && collate.is_none() && placement_policy.is_none() {
        return Err(Error::unsupported("ALTER DATABASE without options"));
    }
    Ok((
        Statement::AlterDatabase(AlterDatabaseStmt {
            name,
            charset,
            collate,
            placement_policy,
        }),
        end,
    ))
}

fn parse_create_user(bytes: &[u8], mut i: usize) -> Result<(Statement, usize)> {
    i = skip_ws(bytes, i);
    let if_not_exists = if keyword_at(bytes, i, "IF") {
        let after_if = skip_ws(bytes, i + 2);
        if keyword_at(bytes, after_if, "NOT") {
            let after_not = skip_ws(bytes, after_if + 3);
            if keyword_at(bytes, after_not, "EXISTS") {
                i = skip_ws(bytes, after_not + "EXISTS".len());
                true
            } else {
                false
            }
        } else {
            false
        }
    } else {
        false
    };
    let mut users = Vec::new();
    loop {
        i = skip_ws(bytes, i);
        let (user, after_user) = read_user_identity(bytes, i)?;
        let (opts, after_opts) = parse_user_options(bytes, skip_ws(bytes, after_user))?;
        i = after_opts;
        users.push(opts.into_spec(user));
        if i < bytes.len() && bytes[i] == b',' {
            i += 1;
            continue;
        }
        if i < bytes.len() && bytes[i] != b';' {
            return Err(unexpected_user_option(bytes, i));
        }
        break;
    }
    if users.is_empty() {
        return Err(Error::unsupported("CREATE USER without users"));
    }
    Ok((
        Statement::CreateUser(CreateUserStmt {
            if_not_exists,
            users,
        }),
        i,
    ))
}

/// Parsed user-attribute suffix shared by `CREATE USER` and `ALTER USER`.
#[derive(Default)]
struct ParsedUserOptions {
    auth: Option<String>,
    auth_plugin: Option<String>,
    auth_is_hash: bool,
    resource_group: Option<String>,
    comment: Option<String>,
    attribute: Option<String>,
    require: Option<RequireClause>,
    password_expire: Option<PasswordExpireOption>,
    password_history: Option<Option<u64>>,
    password_reuse: Option<Option<u64>>,
}

impl ParsedUserOptions {
    fn into_spec(self, user: UserIdentity) -> UserSpec {
        UserSpec {
            user,
            auth: self.auth,
            auth_plugin: self.auth_plugin,
            auth_is_hash: self.auth_is_hash,
            resource_group: self.resource_group,
            comment: self.comment,
            attribute: self.attribute,
            require: self.require,
            password_expire: self.password_expire,
            password_history: self.password_history,
            password_reuse: self.password_reuse,
        }
    }
}

/// Read an unsigned decimal literal; `None` leaves `i` untouched so the caller
/// can report TiDB's 1064 at the offending byte.
fn read_uint(bytes: &[u8], i: usize) -> Option<(u64, usize)> {
    let mut j = i;
    while j < bytes.len() && bytes[j].is_ascii_digit() {
        j += 1;
    }
    if j == i {
        return None;
    }
    let text = std::str::from_utf8(&bytes[i..j]).ok()?;
    text.parse::<u64>().ok().map(|value| (value, j))
}

/// Parse a user-attribute suffix shared by `CREATE USER` and `ALTER USER`:
/// `IDENTIFIED [WITH 'plugin'] [BY 'pwd'|AS 'hash']` / `REQUIRE …` /
/// `COMMENT '…'` / `RESOURCE GROUP name` / `PASSWORD EXPIRE …` /
/// `PASSWORD HISTORY n` / `PASSWORD REUSE INTERVAL n DAY`, in any order.
fn parse_user_options(bytes: &[u8], mut i: usize) -> Result<(ParsedUserOptions, usize)> {
    let mut opts = ParsedUserOptions::default();
    loop {
        i = skip_ws(bytes, i);
        if keyword_at(bytes, i, "IDENTIFIED") {
            i = skip_ws(bytes, i + "IDENTIFIED".len());
            if keyword_at(bytes, i, "WITH") {
                i = skip_ws(bytes, i + "WITH".len());
                let (plugin, after_plugin) = read_quoted_or_ident(bytes, i);
                if plugin.is_empty() {
                    return Err(Error::unsupported("IDENTIFIED WITH without plugin"));
                }
                opts.auth_plugin = Some(plugin);
                i = skip_ws(bytes, after_plugin);
                if keyword_at(bytes, i, "BY") {
                    i = skip_ws(bytes, i + "BY".len());
                    let (pwd, after_pwd) = read_quoted_or_ident(bytes, i);
                    opts.auth = Some(pwd);
                    opts.auth_is_hash = false;
                    i = skip_ws(bytes, after_pwd);
                } else if keyword_at(bytes, i, "AS") {
                    i = skip_ws(bytes, i + "AS".len());
                    let (hash, after_hash) = read_quoted_or_ident(bytes, i);
                    opts.auth = Some(hash);
                    opts.auth_is_hash = true;
                    i = skip_ws(bytes, after_hash);
                }
                continue;
            }
            if !keyword_at(bytes, i, "BY") {
                return Err(Error::unsupported("IDENTIFIED without BY"));
            }
            i = skip_ws(bytes, i + "BY".len());
            if keyword_at(bytes, i, "PASSWORD") {
                i = skip_ws(bytes, i + "PASSWORD".len());
            }
            let (pwd, after_pwd) = read_quoted_or_ident(bytes, i);
            opts.auth = Some(pwd);
            i = skip_ws(bytes, after_pwd);
            continue;
        }
        if keyword_at(bytes, i, "REQUIRE") {
            let (clause, after) = parse_require_clause(bytes, skip_ws(bytes, i + "REQUIRE".len()))?;
            opts.require = Some(clause);
            i = skip_ws(bytes, after);
            continue;
        }
        if keyword_at(bytes, i, "COMMENT") {
            let start = skip_ws(bytes, i + "COMMENT".len());
            let (text, end) = read_quoted_or_ident(bytes, start);
            opts.comment = Some(text);
            i = skip_ws(bytes, end);
            continue;
        }
        if keyword_at(bytes, i, "ATTRIBUTE") {
            let start = skip_ws(bytes, i + "ATTRIBUTE".len());
            let (text, end) = read_quoted_or_ident(bytes, start);
            opts.attribute = Some(text);
            i = skip_ws(bytes, end);
            continue;
        }
        if keyword_at(bytes, i, "RESOURCE") {
            i = skip_ws(bytes, i + "RESOURCE".len());
            if !keyword_at(bytes, i, "GROUP") {
                return Err(Error::unsupported("RESOURCE without GROUP"));
            }
            i = skip_ws(bytes, i + "GROUP".len());
            let (group, end) = read_quoted_or_ident(bytes, i);
            opts.resource_group = Some(group);
            i = skip_ws(bytes, end);
            continue;
        }
        if keyword_at(bytes, i, "PASSWORD") {
            let after = skip_ws(bytes, i + "PASSWORD".len());
            if keyword_at(bytes, after, "EXPIRE") {
                let mut j = skip_ws(bytes, after + "EXPIRE".len());
                if keyword_at(bytes, j, "DEFAULT") {
                    opts.password_expire = Some(PasswordExpireOption::Default);
                    j = skip_ws(bytes, j + "DEFAULT".len());
                } else if keyword_at(bytes, j, "NEVER") {
                    opts.password_expire = Some(PasswordExpireOption::Never);
                    j = skip_ws(bytes, j + "NEVER".len());
                } else if keyword_at(bytes, j, "INTERVAL") {
                    let value_at = skip_ws(bytes, j + "INTERVAL".len());
                    let Some((days, after_days)) = read_uint(bytes, value_at) else {
                        i = value_at;
                        break;
                    };
                    let day_at = skip_ws(bytes, after_days);
                    if !keyword_at(bytes, day_at, "DAY") {
                        i = day_at;
                        break;
                    }
                    opts.password_expire = Some(PasswordExpireOption::Interval(days));
                    j = skip_ws(bytes, day_at + "DAY".len());
                } else {
                    opts.password_expire = Some(PasswordExpireOption::Expire);
                }
                i = j;
                continue;
            }
            if keyword_at(bytes, after, "HISTORY") {
                let value_at = skip_ws(bytes, after + "HISTORY".len());
                if keyword_at(bytes, value_at, "DEFAULT") {
                    opts.password_history = Some(None);
                    i = skip_ws(bytes, value_at + "DEFAULT".len());
                    continue;
                }
                let Some((count, after_count)) = read_uint(bytes, value_at) else {
                    i = value_at;
                    break;
                };
                opts.password_history = Some(Some(count));
                i = skip_ws(bytes, after_count);
                continue;
            }
            if keyword_at(bytes, after, "REUSE") {
                let interval_at = skip_ws(bytes, after + "REUSE".len());
                if !keyword_at(bytes, interval_at, "INTERVAL") {
                    i = interval_at;
                    break;
                }
                let value_at = skip_ws(bytes, interval_at + "INTERVAL".len());
                if keyword_at(bytes, value_at, "DEFAULT") {
                    opts.password_reuse = Some(None);
                    i = skip_ws(bytes, value_at + "DEFAULT".len());
                    continue;
                }
                let Some((days, after_days)) = read_uint(bytes, value_at) else {
                    i = value_at;
                    break;
                };
                let day_at = skip_ws(bytes, after_days);
                if !keyword_at(bytes, day_at, "DAY") {
                    i = day_at;
                    break;
                }
                opts.password_reuse = Some(Some(days));
                i = skip_ws(bytes, day_at + "DAY".len());
                continue;
            }
        }
        break;
    }
    Ok((opts, i))
}

/// TiDB 1064 for a trailing user option the grammar does not take
/// (`CREATE USER u require ssl ssl`): the reported column is the last byte of
/// the offending token and `near` starts at that token.
fn unexpected_user_option(bytes: &[u8], i: usize) -> Error {
    let token_len = bytes[i..]
        .iter()
        .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_')
        .count()
        .max(1);
    syntax_error_at(bytes, i, i + token_len - 1)
}

/// TLS cipher names TiDB accepts in `REQUIRE CIPHER '…'`
/// (`pkg/util/collate` / `sql/auth` keep the same list).
const SUPPORTED_CIPHERS: &[&str] = &[
    "AES128-GCM-SHA256",
    "AES256-GCM-SHA384",
    "AES128-CBC-SHA",
    "AES256-CBC-SHA",
    "DES-CBC3-SHA",
    "ECDHE-ECDSA-AES128-GCM-SHA256",
    "ECDHE-ECDSA-AES256-GCM-SHA384",
    "ECDHE-ECDSA-CHACHA20-POLY1305",
    "ECDHE-RSA-AES128-GCM-SHA256",
    "ECDHE-RSA-AES256-GCM-SHA384",
    "ECDHE-RSA-CHACHA20-POLY1305",
    "RC4-SHA",
    "TLS_AES_128_GCM_SHA256",
    "TLS_AES_256_GCM_SHA384",
    "TLS_CHACHA20_POLY1305_SHA256",
];

/// TiDB validates an X509 name as a `/attr=value` sequence whose attribute is
/// a known DN field and whose value holds no `=` (`invalid X509_NAME input`).
fn valid_x509_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix('/') else {
        return false;
    };
    for part in rest.split('/') {
        let Some((attr, value)) = part.split_once('=') else {
            return false;
        };
        if value.is_empty() || value.contains('=') {
            return false;
        }
        let known = ["C", "ST", "L", "O", "OU", "CN"]
            .iter()
            .any(|field| attr.eq_ignore_ascii_case(field));
        if !known {
            return false;
        }
    }
    true
}

/// `REQUIRE {NONE|SSL|X509|ISSUER '…'|SUBJECT '…'|CIPHER '…'}` (clauses may be
/// joined by `AND`, as in `GRANT … REQUIRE issuer '…' and subject '…'`).
fn parse_require_clause(bytes: &[u8], mut i: usize) -> Result<(RequireClause, usize)> {
    let mut clause = RequireClause::default();
    loop {
        i = skip_ws(bytes, i);
        if keyword_at(bytes, i, "NONE") {
            if clause.none {
                break;
            }
            clause.none = true;
            i += "NONE".len();
            continue;
        }
        if keyword_at(bytes, i, "SSL") {
            if clause.ssl {
                break;
            }
            clause.ssl = true;
            i += "SSL".len();
            continue;
        }
        if keyword_at(bytes, i, "X509") {
            if clause.x509 {
                break;
            }
            clause.x509 = true;
            i += "X509".len();
            continue;
        }
        if keyword_at(bytes, i, "AND") {
            i += "AND".len();
            continue;
        }
        let kind = if keyword_at(bytes, i, "ISSUER") {
            Some(("ISSUER", "ISSUER".len()))
        } else if keyword_at(bytes, i, "SUBJECT") {
            Some(("SUBJECT", "SUBJECT".len()))
        } else if keyword_at(bytes, i, "CIPHER") {
            Some(("CIPHER", "CIPHER".len()))
        } else {
            None
        };
        let Some((name, len)) = kind else {
            break;
        };
        // Duplicates are rejected while parsing (TiDB's grammar does the same,
        // before any X509 name is validated).
        let slot = match name {
            "ISSUER" => &mut clause.issuer,
            "SUBJECT" => &mut clause.subject,
            _ => &mut clause.cipher,
        };
        if slot.is_some() {
            return Err(Error::new(
                sealdb_errno::ERR_UNKNOWN_ERROR,
                format!("Duplicate require {name} clause"),
            ));
        }
        let value_at = skip_ws(bytes, i + len);
        let (value, after) = read_quoted_or_ident(bytes, value_at);
        // MySQL unescapes the quoted literal before it reaches the server, so
        // `'/CN=TiDB\OU=PingCAP'` is seen as `/CN=TiDBOU=PingCAP`.
        let value = match value_at < bytes.len() && matches!(bytes[value_at], b'\'' | b'"') {
            true => unescape_mysql_literal(&value, bytes[value_at]),
            false => value,
        };
        *slot = Some(value);
        i = skip_ws(bytes, after);
    }
    // Semantic checks run after the clause list is complete.
    if let Some(issuer) = &clause.issuer
        && !valid_x509_name(issuer)
    {
        return Err(Error::new(
            sealdb_errno::ERR_UNKNOWN_ERROR,
            format!("invalid X509_NAME input: {issuer}"),
        ));
    }
    if let Some(subject) = &clause.subject
        && !valid_x509_name(subject)
    {
        return Err(Error::new(
            sealdb_errno::ERR_UNKNOWN_ERROR,
            format!("invalid X509_NAME input: {subject}"),
        ));
    }
    if let Some(cipher) = &clause.cipher
        && !SUPPORTED_CIPHERS
            .iter()
            .any(|supported| supported.eq_ignore_ascii_case(cipher))
    {
        return Err(Error::new(
            sealdb_errno::ERR_UNKNOWN_ERROR,
            format!("Unsupported cipher suit: {cipher}"),
        ));
    }
    Ok((clause, i))
}

/// `ALTER USER [IF EXISTS] 'u'@'%' {IDENTIFIED … | COMMENT '…' | PASSWORD …}`
/// — sqlparser has no MySQL grammar for it.
fn parse_alter_user(bytes: &[u8], mut i: usize) -> Result<(Statement, usize)> {
    i = skip_ws(bytes, i);
    let if_exists = if keyword_at(bytes, i, "IF") {
        let after_if = skip_ws(bytes, i + "IF".len());
        if keyword_at(bytes, after_if, "EXISTS") {
            i = skip_ws(bytes, after_if + "EXISTS".len());
            true
        } else {
            false
        }
    } else {
        false
    };
    let mut users = Vec::new();
    loop {
        i = skip_ws(bytes, i);
        let (user, after_user) = read_user_identity(bytes, i)?;
        // TiDB's grammar allows `IDENTIFIED BY '…'` after `USER()` /
        // `CURRENT_USER()`, but not the legacy `IDENTIFIED BY PASSWORD '…'`.
        if user.username.is_empty() && user.hostname.is_empty() {
            let mut j = skip_ws(bytes, after_user);
            if keyword_at(bytes, j, "IDENTIFIED") {
                j = skip_ws(bytes, j + "IDENTIFIED".len());
                if keyword_at(bytes, j, "BY") {
                    let pwd = skip_ws(bytes, j + "BY".len());
                    if keyword_at(bytes, pwd, "PASSWORD") {
                        return Err(syntax_error_at(bytes, pwd, pwd + "PASSWORD".len() - 1));
                    }
                }
            }
        }
        let (opts, after_opts) = parse_user_options(bytes, skip_ws(bytes, after_user))?;
        users.push(opts.into_spec(user));
        i = after_opts;
        if i < bytes.len() && bytes[i] == b',' {
            i += 1;
            continue;
        }
        if i < bytes.len() && bytes[i] != b';' {
            return Err(unexpected_user_option(bytes, i));
        }
        break;
    }
    if users.is_empty() {
        return Err(Error::unsupported("ALTER USER without users"));
    }
    Ok((Statement::AlterUser(AlterUserStmt { if_exists, users }), i))
}

fn parse_drop_user(bytes: &[u8], mut i: usize) -> Result<(Statement, usize)> {
    i = skip_ws(bytes, i);
    let if_exists = if keyword_at(bytes, i, "IF") {
        let after_if = skip_ws(bytes, i + 2);
        if keyword_at(bytes, after_if, "EXISTS") {
            i = skip_ws(bytes, after_if + "EXISTS".len());
            true
        } else {
            false
        }
    } else {
        false
    };
    let (users, end) = parse_user_list(bytes, i)?;
    if users.is_empty() {
        return Err(Error::unsupported("DROP USER without users"));
    }
    Ok((Statement::DropUser(DropUserStmt { if_exists, users }), end))
}

/// `SET DEFAULT ROLE {NONE | ALL | role[, …]} TO user[, …]`. Default roles
/// become active on the next login (TiDB `SetDefaultRoleStmt`).
fn try_parse_set_default_role(bytes: &[u8], start: usize) -> Result<Option<(Statement, usize)>> {
    let mut i = skip_ws(bytes, start + "SET".len());
    if !keyword_at(bytes, i, "DEFAULT") {
        return Ok(None);
    }
    i = skip_ws(bytes, i + "DEFAULT".len());
    if !keyword_at(bytes, i, "ROLE") {
        return Ok(None);
    }
    i = skip_ws(bytes, i + "ROLE".len());
    let kind = if keyword_at(bytes, i, "NONE") {
        i = skip_ws(bytes, i + "NONE".len());
        SetRoleKind::None
    } else if keyword_at(bytes, i, "ALL") {
        i = skip_ws(bytes, i + "ALL".len());
        SetRoleKind::All
    } else {
        let roles_start = i;
        let mut depth: i32 = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'(' => depth += 1,
                b')' => depth = depth.saturating_sub(1),
                b'\'' | b'"' | b'`' => {
                    let q = bytes[i];
                    i += 1;
                    while i < bytes.len() && bytes[i] != q {
                        i += 1;
                    }
                }
                _ if depth == 0 && keyword_at(bytes, i, "TO") => break,
                _ => {}
            }
            i += 1;
        }
        let roles = parse_role_list(&bytes[roles_start..i])?;
        if roles.is_empty() {
            return Ok(None);
        }
        SetRoleKind::Roles(roles)
    };
    if !keyword_at(bytes, i, "TO") {
        return Ok(None);
    }
    i = skip_ws(bytes, i + "TO".len());
    let (users, end) = parse_user_list(bytes, i)?;
    if users.is_empty() {
        return Err(Error::unsupported("SET DEFAULT ROLE without users"));
    }
    Ok(Some((
        Statement::SetDefaultRole(SetDefaultRoleStmt { kind, users }),
        end,
    )))
}

/// sqlparser rejects MySQL `GRANT role TO user` / dynamic privs like
/// `GRANT BACKUP_ADMIN ON *.*`. Replace with `SET NAMES '__sealdb_role__'`
/// and re-attach after lower.
fn extract_role_grants(sql: &str) -> Result<(String, Vec<Option<Statement>>)> {
    let bytes = sql.as_bytes();
    let mut out = String::new();
    let mut ops = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "SET")
            && let Some((stmt, end)) = try_parse_set_default_role(bytes, i)?
        {
            out.push_str("SET NAMES '__sealdb_role__'");
            ops.push(Some(stmt));
            i = end;
            continue;
        }
        if keyword_at(bytes, i, "GRANT") {
            if let Some((stmt, end)) = try_parse_grant_role(bytes, i)? {
                out.push_str("SET NAMES '__sealdb_role__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
            if let Some((stmt, end)) = try_parse_dynamic_grant(bytes, i)? {
                out.push_str("SET NAMES '__sealdb_role__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
            if let Some((stmt, end)) = try_parse_table_priv_grant(bytes, i)? {
                out.push_str("SET NAMES '__sealdb_role__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
        }
        if keyword_at(bytes, i, "REVOKE") {
            if let Some((stmt, end)) = try_parse_revoke_role(bytes, i)? {
                out.push_str("SET NAMES '__sealdb_role__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
            if let Some((stmt, end)) = try_parse_dynamic_revoke(bytes, i)? {
                out.push_str("SET NAMES '__sealdb_role__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
            if let Some((stmt, end)) = try_parse_table_priv_revoke(bytes, i)? {
                out.push_str("SET NAMES '__sealdb_role__'");
                ops.push(Some(stmt));
                i = end;
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    Ok((out, ops))
}

fn try_parse_dynamic_grant(bytes: &[u8], start: usize) -> Result<Option<(Statement, usize)>> {
    let mut i = skip_ws(bytes, start + "GRANT".len());
    let (privs, after_privs) = parse_dynamic_priv_list(bytes, i)?;
    if privs.is_empty() {
        return Ok(None);
    }
    i = skip_ws(bytes, after_privs);
    if !keyword_at(bytes, i, "ON") {
        return Ok(None);
    }
    i = skip_ws(bytes, i + "ON".len());
    // Dynamic privileges are global (`*.*`).
    if !(i + 2 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'.' && bytes[i + 2] == b'*') {
        return Ok(None);
    }
    i = skip_ws(bytes, i + 3);
    if !keyword_at(bytes, i, "TO") {
        return Ok(None);
    }
    i = skip_ws(bytes, i + "TO".len());
    let (users, mut end) = parse_user_list(bytes, i)?;
    end = skip_ws(bytes, end);
    let mut with_grant = false;
    if keyword_at(bytes, end, "WITH") {
        let after_with = skip_ws(bytes, end + "WITH".len());
        if keyword_at(bytes, after_with, "GRANT") {
            let after_grant = skip_ws(bytes, after_with + "GRANT".len());
            if keyword_at(bytes, after_grant, "OPTION") {
                with_grant = true;
                end = after_grant + "OPTION".len();
            }
        }
    }
    Ok(Some((
        Statement::Grant(GrantStmt {
            privs: Vec::new(),
            level: GrantLevel {
                level: GrantLevelType::Global,
                db_name: String::new(),
                table_name: String::new(),
            },
            users,
            with_grant,
            dynamic_privs: privs,
            auth: None,
            require: None,
        }),
        end,
    )))
}

fn try_parse_dynamic_revoke(bytes: &[u8], start: usize) -> Result<Option<(Statement, usize)>> {
    let mut i = skip_ws(bytes, start + "REVOKE".len());
    let (privs, after_privs) = parse_dynamic_priv_list(bytes, i)?;
    if privs.is_empty() {
        return Ok(None);
    }
    i = skip_ws(bytes, after_privs);
    if !keyword_at(bytes, i, "ON") {
        return Ok(None);
    }
    i = skip_ws(bytes, i + "ON".len());
    if !(i + 2 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'.' && bytes[i + 2] == b'*') {
        return Ok(None);
    }
    i = skip_ws(bytes, i + 3);
    if !keyword_at(bytes, i, "FROM") {
        return Ok(None);
    }
    i = skip_ws(bytes, i + "FROM".len());
    let (users, end) = parse_user_list(bytes, i)?;
    Ok(Some((
        Statement::Revoke(RevokeStmt {
            privs: Vec::new(),
            level: GrantLevel {
                level: GrantLevelType::Global,
                db_name: String::new(),
                table_name: String::new(),
            },
            users,
            grant_option: false,
            dynamic_privs: privs,
        }),
        end,
    )))
}

/// MySQL table-level privileges sqlparser cannot parse — notably the two-word
/// `SHOW VIEW` (`GRANT SHOW VIEW ON db.v TO u`, `GRANT SELECT, SHOW VIEW …`).
/// Returns `None` unless the list contains such a privilege so ordinary
/// GRANT/REVOKE statements stay on the sqlparser path.
fn try_parse_table_priv_grant(bytes: &[u8], start: usize) -> Result<Option<(Statement, usize)>> {
    let i = skip_ws(bytes, start + "GRANT".len());
    // Bare `GRANT USAGE …` grants nothing but is valid MySQL/TiDB.
    let usage_only = keyword_at(bytes, i, "USAGE");
    let Some((privs, dynamic_privs, after)) = parse_table_priv_list(bytes, i)? else {
        return Ok(None);
    };
    if privs.is_empty() && dynamic_privs.is_empty() && !usage_only {
        return Ok(None);
    }
    let mut i = skip_ws(bytes, after);
    if !keyword_at(bytes, i, "ON") {
        return Ok(None);
    }
    i = skip_ws(bytes, i + "ON".len());
    let Some((level, after)) = parse_table_priv_level(bytes, i)? else {
        return Ok(None);
    };
    i = skip_ws(bytes, after);
    if !keyword_at(bytes, i, "TO") {
        return Ok(None);
    }
    i = skip_ws(bytes, i + "TO".len());
    let (users, mut end) = parse_user_list(bytes, i)?;
    end = skip_ws(bytes, end);
    let mut with_grant = false;
    if keyword_at(bytes, end, "WITH") {
        let after_with = skip_ws(bytes, end + "WITH".len());
        if keyword_at(bytes, after_with, "GRANT") {
            let after_grant = skip_ws(bytes, after_with + "GRANT".len());
            if keyword_at(bytes, after_grant, "OPTION") {
                with_grant = true;
                end = after_grant + "OPTION".len();
            }
        }
    }
    Ok(Some((
        Statement::Grant(GrantStmt {
            privs,
            level,
            users,
            with_grant,
            dynamic_privs,
            auth: None,
            require: None,
        }),
        end,
    )))
}

fn try_parse_table_priv_revoke(bytes: &[u8], start: usize) -> Result<Option<(Statement, usize)>> {
    let mut i = skip_ws(bytes, start + "REVOKE".len());
    let mut grant_option = false;
    let mut grant_option_for = false;
    // MySQL `REVOKE GRANT OPTION ON level FROM user` lists no privileges.
    let mut only_grant_option = false;
    if keyword_at(bytes, i, "GRANT") {
        let after = skip_ws(bytes, i + "GRANT".len());
        if keyword_at(bytes, after, "OPTION") {
            let after = skip_ws(bytes, after + "OPTION".len());
            if keyword_at(bytes, after, "FOR") {
                grant_option = true;
                grant_option_for = true;
                i = skip_ws(bytes, after + "FOR".len());
            } else if keyword_at(bytes, after, "ON") {
                grant_option = true;
                only_grant_option = true;
                i = after;
            }
        }
    }
    let (mut privs, dynamic_privs, after) = if only_grant_option {
        (Vec::new(), Vec::new(), i)
    } else {
        let Some((privs, dynamic_privs, after)) = parse_table_priv_list(bytes, i)? else {
            return Ok(None);
        };
        (privs, dynamic_privs, after)
    };
    // `REVOKE GRANT OPTION FOR priv ...` clears only the grant option bit and
    // keeps the named privileges granted.
    if grant_option_for {
        privs.clear();
    }
    let mut i = skip_ws(bytes, after);
    // `REVOKE priv, GRANT OPTION ON …`: revoke the named privileges *and*
    // their grant option.
    if keyword_at(bytes, i, "GRANT") {
        let after_grant = skip_ws(bytes, i + "GRANT".len());
        if keyword_at(bytes, after_grant, "OPTION") {
            grant_option = true;
            i = skip_ws(bytes, after_grant + "OPTION".len());
        }
    }
    if !keyword_at(bytes, i, "ON") {
        return Ok(None);
    }
    i = skip_ws(bytes, i + "ON".len());
    let Some((level, after)) = parse_table_priv_level(bytes, i)? else {
        return Ok(None);
    };
    i = skip_ws(bytes, after);
    if !keyword_at(bytes, i, "FROM") {
        return Ok(None);
    }
    i = skip_ws(bytes, i + "FROM".len());
    let (users, end) = parse_user_list(bytes, i)?;
    Ok(Some((
        Statement::Revoke(RevokeStmt {
            privs,
            level,
            users,
            grant_option,
            dynamic_privs,
        }),
        end,
    )))
}

/// `(privileges, dynamic privileges, next offset)` of a GRANT/REVOKE list.
type TablePrivList = Option<(Vec<PrivElem>, Vec<String>, usize)>;

fn parse_table_priv_list(bytes: &[u8], mut i: usize) -> Result<TablePrivList> {
    let mut privs = Vec::new();
    let mut dynamic_privs = Vec::new();
    loop {
        i = skip_ws(bytes, i);
        // `REVOKE SELECT, GRANT OPTION ON …`: the trailing grant-option clause
        // ends the privilege list (handled by the caller).
        if keyword_at(bytes, i, "GRANT") {
            let after_grant = skip_ws(bytes, i + "GRANT".len());
            if keyword_at(bytes, after_grant, "OPTION") {
                break;
            }
        }
        // TiDB dynamic privileges (`CONNECTION_ADMIN`, `ROLE_ADMIN`, …) live in
        // the same list as static ones but have their own grant table.
        let (dyns, next) = parse_dynamic_priv_list(bytes, i)?;
        if !dyns.is_empty() {
            dynamic_privs.extend(dyns);
            i = skip_ws(bytes, next);
            if matches!(bytes.get(i), Some(b',')) {
                i += 1;
                continue;
            }
            break;
        }
        // `GRANT ALL [PRIVILEGES]`.
        if keyword_at(bytes, i, "ALL") {
            let mut next = skip_ws(bytes, i + "ALL".len());
            if keyword_at(bytes, next, "PRIVILEGES") {
                next = skip_ws(bytes, next + "PRIVILEGES".len());
            }
            if matches!(bytes.get(next), Some(b',')) || keyword_at(bytes, next, "ON") {
                privs.push(PrivElem {
                    tp: PrivilegeType::ALL,
                    cols: Vec::new(),
                });
                i = next;
                if matches!(bytes.get(i), Some(b',')) {
                    i += 1;
                    continue;
                }
                break;
            }
            return Ok(None);
        }
        // `USAGE` grants no privilege.
        if keyword_at(bytes, i, "USAGE") {
            i = skip_ws(bytes, i + "USAGE".len());
            if keyword_at(bytes, i, "ON") {
                break;
            }
            return Ok(None);
        }
        let Some((tp, mut next)) = static_priv_at(bytes, i) else {
            // Unknown privilege (dynamic privileges are handled before this
            // point): let sqlparser try.
            return Ok(None);
        };
        next = skip_ws(bytes, next);
        let mut cols = Vec::new();
        if matches!(bytes.get(next), Some(b'(')) {
            let (parsed, after) = parse_priv_columns(bytes, next)?;
            cols = parsed;
            next = skip_ws(bytes, after);
        }
        privs.push(PrivElem { tp, cols });
        i = next;
        if matches!(bytes.get(i), Some(b',')) {
            i += 1;
            continue;
        }
        break;
    }
    Ok(Some((privs, dynamic_privs, i)))
}

/// Longest-first static privilege keyword match (`CREATE ROUTINE` before
/// `CREATE`, `REPLICATION CLIENT` before …).
fn static_priv_at(bytes: &[u8], i: usize) -> Option<(PrivilegeType, usize)> {
    const PRIVS: [(&str, PrivilegeType); 31] = [
        ("CREATE TEMPORARY TABLES", PrivilegeType::CREATE_TEMP_TABLES),
        ("ALTER ROUTINE", PrivilegeType::ALTER_ROUTINE),
        ("CREATE ROUTINE", PrivilegeType::CREATE_ROUTINE),
        ("CREATE TABLESPACE", PrivilegeType::CREATE_TABLESPACE),
        ("REPLICATION CLIENT", PrivilegeType::REPLICATION_CLIENT),
        ("REPLICATION SLAVE", PrivilegeType::REPLICATION_SLAVE),
        ("CREATE USER", PrivilegeType::CREATE_USER),
        ("CREATE ROLE", PrivilegeType::CREATE_ROLE),
        ("CREATE VIEW", PrivilegeType::CREATE_VIEW),
        ("SHOW VIEW", PrivilegeType::SHOW_VIEW),
        ("LOCK TABLES", PrivilegeType::LOCK_TABLES),
        ("DROP ROLE", PrivilegeType::DROP_ROLE),
        ("SYSTEM_USER", PrivilegeType::SYSTEM_USER),
        ("SELECT", PrivilegeType::SELECT),
        ("INSERT", PrivilegeType::INSERT),
        ("UPDATE", PrivilegeType::UPDATE),
        ("DELETE", PrivilegeType::DELETE),
        ("CREATE", PrivilegeType::CREATE),
        ("DROP", PrivilegeType::DROP),
        ("RELOAD", PrivilegeType::RELOAD),
        ("SHUTDOWN", PrivilegeType::SHUTDOWN),
        ("PROCESS", PrivilegeType::PROCESS),
        ("FILE", PrivilegeType::FILE),
        ("REFERENCES", PrivilegeType::REFERENCES),
        ("INDEX", PrivilegeType::INDEX),
        ("ALTER", PrivilegeType::ALTER),
        ("SUPER", PrivilegeType::SUPER),
        ("EXECUTE", PrivilegeType::EXECUTE),
        ("EVENT", PrivilegeType::EVENT),
        ("TRIGGER", PrivilegeType::TRIGGER),
        ("CONFIG", PrivilegeType::CONFIG),
    ];
    for (keyword, tp) in PRIVS {
        if !keyword_at(bytes, i, keyword) {
            continue;
        }
        let next = skip_ws(bytes, i + keyword.len());
        // `SELECT …` must not swallow `SELECT` inside another word.
        if keyword.len() < 3 {
            continue;
        }
        return Some((tp, next));
    }
    None
}

fn parse_priv_columns(bytes: &[u8], mut i: usize) -> Result<(Vec<String>, usize)> {
    // i points at `(`.
    i += 1;
    let mut cols = Vec::new();
    loop {
        i = skip_ws(bytes, i);
        let (name, next) = read_quoted_or_ident(bytes, i);
        if name.is_empty() {
            return Ok((cols, i));
        }
        cols.push(name);
        i = skip_ws(bytes, next);
        if matches!(bytes.get(i), Some(b',')) {
            i += 1;
            continue;
        }
        if matches!(bytes.get(i), Some(b')')) {
            i += 1;
        }
        break;
    }
    Ok((cols, i))
}

fn parse_table_priv_level(bytes: &[u8], mut i: usize) -> Result<Option<(GrantLevel, usize)>> {
    i = skip_ws(bytes, i);
    if bytes.get(i) == Some(&b'*') {
        let mut j = skip_ws(bytes, i + 1);
        if bytes.get(j) != Some(&b'.') {
            // `GRANT … ON *` targets every table in the session database.
            return Ok(Some((
                GrantLevel {
                    level: GrantLevelType::DB,
                    db_name: String::new(),
                    table_name: String::new(),
                },
                skip_ws(bytes, i + 1),
            )));
        }
        j = skip_ws(bytes, j + 1);
        if bytes.get(j) != Some(&b'*') {
            return Ok(None);
        }
        return Ok(Some((
            GrantLevel {
                level: GrantLevelType::Global,
                db_name: String::new(),
                table_name: String::new(),
            },
            skip_ws(bytes, j + 1),
        )));
    }
    let (first, next) = read_quoted_or_ident(bytes, i);
    if first.is_empty() {
        return Ok(None);
    }
    let j = skip_ws(bytes, next);
    if bytes.get(j) != Some(&b'.') {
        return Ok(Some((
            GrantLevel {
                level: GrantLevelType::Table,
                db_name: String::new(),
                table_name: first,
            },
            j,
        )));
    }
    let mut k = skip_ws(bytes, j + 1);
    if bytes.get(k) == Some(&b'*') {
        return Ok(Some((
            GrantLevel {
                level: GrantLevelType::DB,
                db_name: first,
                table_name: String::new(),
            },
            skip_ws(bytes, k + 1),
        )));
    }
    let (second, end) = read_quoted_or_ident(bytes, k);
    if second.is_empty() {
        return Ok(None);
    }
    k = end;
    Ok(Some((
        GrantLevel {
            level: GrantLevelType::Table,
            db_name: first,
            table_name: second,
        },
        k,
    )))
}

fn parse_dynamic_priv_list(bytes: &[u8], mut i: usize) -> Result<(Vec<String>, usize)> {
    let mut privs = Vec::new();
    loop {
        i = skip_ws(bytes, i);
        let (name, next) = read_quoted_or_ident(bytes, i);
        if name.is_empty() || is_static_or_reserved_priv(bytes, i, &name) {
            break;
        }
        privs.push(name.to_ascii_uppercase());
        i = skip_ws(bytes, next);
        // Only consume the comma when another dynamic privilege follows;
        // otherwise leave it for the mixed static/dynamic caller
        // (`GRANT CONNECTION_ADMIN, PROCESS ON *.*`).
        if i < bytes.len() && bytes[i] == b',' {
            let after_comma = skip_ws(bytes, i + 1);
            let (peek, _) = read_quoted_or_ident(bytes, after_comma);
            if !peek.is_empty() && !is_static_or_reserved_priv(bytes, after_comma, &peek) {
                i = after_comma;
                continue;
            }
        }
        break;
    }
    Ok((privs, i))
}

/// Names that terminate a dynamic-privilege list: `ALL`, `USAGE`,
/// `GRANT OPTION`, and every static privilege (`SELECT`, `SHOW VIEW`, …).
fn is_static_or_reserved_priv(bytes: &[u8], i: usize, name: &str) -> bool {
    if keyword_at(bytes, i, "ALL") || keyword_at(bytes, i, "USAGE") {
        return true;
    }
    if keyword_at(bytes, i, "GRANT") {
        let after = skip_ws(bytes, i + "GRANT".len());
        if keyword_at(bytes, after, "OPTION") || keyword_at(bytes, after, "TO") {
            return true;
        }
    }
    let _ = name;
    static_priv_at(bytes, i).is_some()
}

/// Whether `name` is a dynamic privilege registered with the server. Unknown
/// names are still parsed (TiDB warns 3929) but never stored.
pub fn is_dynamic_priv(name: &str) -> bool {
    matches!(
        name.to_ascii_uppercase().as_str(),
        "BACKUP_ADMIN"
            | "RESTORE_ADMIN"
            | "SYSTEM_VARIABLES_ADMIN"
            | "ROLE_ADMIN"
            | "CONNECTION_ADMIN"
            | "RESTRICTED_TABLES_ADMIN"
            | "RESTRICTED_USER_ADMIN"
            | "RESTRICTED_STATUS_ADMIN"
            | "RESTRICTED_VARIABLES_ADMIN"
            | "RESTRICTED_REPLICA_WRITER_ADMIN"
            | "RESTRICTED_PRIVILEGES_ADMIN"
            | "PLACEMENT_ADMIN"
            | "RESOURCE_GROUP_ADMIN"
            | "RESOURCE_GROUP_USER"
            | "DASHBOARD_CLIENT"
            | "TIDB_SERVER_ADMIN"
            | "TIDB_GC_MANAGER"
            | "TRACE_ADMIN"
            | "BDR_ROLE_ADMIN"
    )
}

fn try_parse_grant_role(bytes: &[u8], start: usize) -> Result<Option<(Statement, usize)>> {
    let mut i = skip_ws(bytes, start + "GRANT".len());
    // Privilege GRANT has ON before TO; role GRANT has TO without a prior ON.
    let roles_start = i;
    let mut saw_on = false;
    let mut depth: i32 = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'\'' | b'"' | b'`' => {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
            }
            _ if depth == 0 && keyword_at(bytes, i, "ON") => {
                saw_on = true;
                break;
            }
            _ if depth == 0 && keyword_at(bytes, i, "TO") => break,
            _ => {}
        }
        i += 1;
    }
    if saw_on || !keyword_at(bytes, i, "TO") {
        return Ok(None);
    }
    let roles = parse_role_list(&bytes[roles_start..i])?;
    i = skip_ws(bytes, i + "TO".len());
    let (users, end) = parse_user_list(bytes, i)?;
    if roles.is_empty() || users.is_empty() {
        return Err(Error::unsupported("GRANT ROLE without roles/users"));
    }
    Ok(Some((
        Statement::GrantRole(GrantRoleStmt { roles, users }),
        end,
    )))
}

fn try_parse_revoke_role(bytes: &[u8], start: usize) -> Result<Option<(Statement, usize)>> {
    let mut i = skip_ws(bytes, start + "REVOKE".len());
    let roles_start = i;
    let mut saw_on = false;
    let mut depth: i32 = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'\'' | b'"' | b'`' => {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
            }
            _ if depth == 0 && keyword_at(bytes, i, "ON") => {
                saw_on = true;
                break;
            }
            _ if depth == 0 && keyword_at(bytes, i, "FROM") => break,
            _ => {}
        }
        i += 1;
    }
    if saw_on || !keyword_at(bytes, i, "FROM") {
        return Ok(None);
    }
    let roles = parse_role_list(&bytes[roles_start..i])?;
    i = skip_ws(bytes, i + "FROM".len());
    let (users, end) = parse_user_list(bytes, i)?;
    if roles.is_empty() || users.is_empty() {
        return Err(Error::unsupported("REVOKE ROLE without roles/users"));
    }
    Ok(Some((
        Statement::RevokeRole(RevokeRoleStmt { roles, users }),
        end,
    )))
}

fn parse_role_list(raw: &[u8]) -> Result<Vec<UserIdentity>> {
    let text = std::str::from_utf8(raw).map_err(|_| Error::new(ERR_PARSE_ERROR, "role list"))?;
    let mut roles = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        // Split `user@host` only at an `@` outside quotes: `'aa@bb'` is one
        // account name (host `%`) while `'u'@'h'` names both parts.
        let mut quote: Option<u8> = None;
        let mut at: Option<usize> = None;
        for (idx, b) in part.bytes().enumerate() {
            match quote {
                Some(q) if b == q => quote = None,
                Some(_) => {}
                None if b == b'\'' || b == b'"' || b == b'`' => quote = Some(b),
                None if b == b'@' => {
                    at = Some(idx);
                    break;
                }
                _ => {}
            }
        }
        let unquote = |value: &str| -> String {
            let value = value.trim();
            value
                .strip_prefix('\'')
                .and_then(|v| v.strip_suffix('\''))
                .or_else(|| value.strip_prefix('`').and_then(|v| v.strip_suffix('`')))
                .or_else(|| value.strip_prefix('"').and_then(|v| v.strip_suffix('"')))
                .unwrap_or(value)
                .to_string()
        };
        match at {
            Some(idx) => roles.push(UserIdentity::new(
                unquote(&part[..idx]),
                unquote(&part[idx + 1..]),
            )),
            None => roles.push(UserIdentity::new(unquote(part), "%")),
        }
    }
    Ok(roles)
}

fn parse_user_list(bytes: &[u8], mut i: usize) -> Result<(Vec<UserIdentity>, usize)> {
    let mut users = Vec::new();
    loop {
        i = skip_ws(bytes, i);
        if i >= bytes.len() || bytes[i] == b';' {
            break;
        }
        let (user, next) = read_user_identity(bytes, i)?;
        users.push(user);
        i = skip_ws(bytes, next);
        if i < bytes.len() && bytes[i] == b',' {
            i += 1;
            continue;
        }
        break;
    }
    Ok((users, i))
}

fn read_user_identity(bytes: &[u8], mut i: usize) -> Result<(UserIdentity, usize)> {
    i = skip_ws(bytes, i);
    // MySQL `CURRENT_USER()` grantee = the session account. An empty identity
    // is the internal "current user" marker.
    if keyword_at(bytes, i, "CURRENT_USER") {
        let mut j = skip_ws(bytes, i + "CURRENT_USER".len());
        if bytes.get(j) == Some(&b'(') {
            let close = skip_ws(bytes, j + 1);
            if bytes.get(close) == Some(&b')') {
                j = close + 1;
            }
        }
        return Ok((UserIdentity::new("", ""), j));
    }
    // `USER()` is the same session account as `CURRENT_USER()`.
    if keyword_at(bytes, i, "USER") {
        let j = skip_ws(bytes, i + "USER".len());
        if bytes.get(j) == Some(&b'(') {
            let close = skip_ws(bytes, j + 1);
            if bytes.get(close) == Some(&b')') {
                return Ok((UserIdentity::new("", ""), close + 1));
            }
        }
    }
    let quoted = matches!(bytes.get(i), Some(b'\'') | Some(b'"') | Some(b'`'));
    let (user, after_user) = read_quoted_or_ident(bytes, i);
    // `''@'localhost'` is MySQL's anonymous account; a missing token is not.
    if user.is_empty() && !quoted {
        return Err(Error::new(ERR_PARSE_ERROR, "missing user"));
    }
    let mut j = skip_ws(bytes, after_user);
    if j < bytes.len() && bytes[j] == b'@' {
        j = skip_ws(bytes, j + 1);
        let (host, after_host) = read_quoted_or_ident(bytes, j);
        return Ok((UserIdentity::new(user, host), after_host));
    }
    Ok((UserIdentity::new(user, "%"), after_user))
}

fn read_quoted_or_ident(bytes: &[u8], i: usize) -> (String, usize) {
    if i >= bytes.len() {
        return (String::new(), i);
    }
    match bytes[i] {
        b'\'' | b'"' | b'`' => {
            let q = bytes[i];
            let mut j = i + 1;
            while j < bytes.len() && bytes[j] != q {
                j += 1;
            }
            let s = String::from_utf8_lossy(&bytes[i + 1..j]).into_owned();
            let end = if j < bytes.len() { j + 1 } else { j };
            (s, end)
        }
        _ => {
            let mut j = i;
            while j < bytes.len() && is_ident_byte(bytes[j]) {
                j += 1;
            }
            (String::from_utf8_lossy(&bytes[i..j]).into_owned(), j)
        }
    }
}

fn role_from_object_name(name: &ObjectName) -> Result<UserIdentity> {
    let parts = object_name_parts(name)?;
    match parts.as_slice() {
        [user] => Ok(UserIdentity::new(user.clone(), "%")),
        [user, host] => Ok(UserIdentity::new(user.clone(), host.clone())),
        _ => Err(Error::unsupported("role name")),
    }
}

/// `PREPARE s FROM @var`: keep the variable reference instead of taking an
/// empty identifier (the session resolves the user variable at prepare time).
fn take_prepare_from_value(bytes: &[u8], i: usize) -> (String, usize) {
    if i < bytes.len() && bytes[i] == b'@' && !(i + 1 < bytes.len() && bytes[i + 1] == b'@') {
        let mut j = i + 1;
        while j < bytes.len() && (is_ident_byte(bytes[j]) || bytes[j] == b'.') {
            j += 1;
        }
        if j > i + 1 {
            return (String::from_utf8_lossy(&bytes[i..j]).into_owned(), j);
        }
    }
    take_explain_format(bytes, i)
}

fn extract_prepare_from(sql: &str) -> (String, Vec<Option<String>>) {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut sqls = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "PREPARE") {
            let after = skip_ws(bytes, i + "PREPARE".len());
            let (name, name_end) = take_ident(bytes, after);
            let after_name = skip_ws(bytes, name_end);
            if !name.is_empty() && keyword_at(bytes, after_name, "FROM") {
                let value_at = skip_ws(bytes, after_name + "FROM".len());
                let (value, end) = take_prepare_from_value(bytes, value_at);
                out.push_str("PREPARE ");
                out.push_str(&name);
                out.push_str(" AS SELECT 1");
                sqls.push(Some(value));
                i = end;
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, sqls)
}

fn take_ident(bytes: &[u8], i: usize) -> (String, usize) {
    if i >= bytes.len() {
        return (String::new(), i);
    }
    if bytes[i] == b'`' || bytes[i] == b'\'' || bytes[i] == b'"' {
        let (value, end) = take_explain_format(bytes, i);
        return (value, end);
    }
    let mut j = i;
    while j < bytes.len() && is_ident_byte(bytes[j]) {
        j += 1;
    }
    (String::from_utf8_lossy(&bytes[i..j]).into_owned(), j)
}

fn lower_set(set: &Set) -> Result<Statement> {
    match set {
        Set::SetTransaction {
            modes, snapshot, ..
        } => {
            if snapshot.is_some() {
                return Err(Error::unsupported("SET TRANSACTION SNAPSHOT"));
            }
            let chars = txn_chars(modes)?;
            Ok(Statement::SetTxn(SetTxnStmt {
                isolation: chars.isolation,
                read_only: chars.read_only,
            }))
        }
        Set::SetNames {
            charset_name,
            collation_name,
        } => {
            let mut assignments = vec![SetAssignment {
                name: "names".to_string(),
                value: charset_name.value.clone(),
                scope: SetVarScope::Session,
            }];
            if let Some(collation) = collation_name {
                assignments.push(SetAssignment {
                    name: "collation_connection".to_string(),
                    value: collation.clone(),
                    scope: SetVarScope::Session,
                });
            }
            Ok(Statement::Set(SetStmt { assignments }))
        }
        Set::SetNamesDefault {} => Ok(Statement::Set(SetStmt {
            assignments: vec![SetAssignment {
                name: "names".to_string(),
                value: "utf8mb4".to_string(),
                scope: SetVarScope::Session,
            }],
        })),
        Set::SingleAssignment {
            scope,
            variable,
            values,
            ..
        } => {
            let (name, var_scope) = set_var_name_and_scope(variable, *scope)?;
            Ok(Statement::Set(SetStmt {
                assignments: vec![SetAssignment {
                    name,
                    value: values.first().map(|v| v.to_string()).unwrap_or_default(),
                    scope: var_scope,
                }],
            }))
        }
        Set::MultipleAssignments { assignments } => Ok(Statement::Set(SetStmt {
            assignments: assignments
                .iter()
                .map(|a| {
                    let (name, scope) = set_var_name_and_scope(&a.name, a.scope)?;
                    Ok(SetAssignment {
                        name,
                        value: a.value.to_string(),
                        scope,
                    })
                })
                .collect::<Result<Vec<_>>>()?,
        })),
        Set::SetRole { role_name, .. } => {
            let kind = match role_name {
                None => SetRoleKind::None,
                Some(ident) if ident.value.eq_ignore_ascii_case("NONE") => SetRoleKind::None,
                Some(ident) if ident.value.eq_ignore_ascii_case("ALL") => SetRoleKind::All,
                Some(ident) => {
                    SetRoleKind::Roles(vec![UserIdentity::new(ident.value.clone(), "%")])
                }
            };
            Ok(Statement::SetRole(SetRoleStmt { kind }))
        }
        other => Err(Error::unsupported(format!("SET {other}"))),
    }
}

/// Isolation and access mode parsed from `START` / `SET TRANSACTION`.
struct TxnChars {
    isolation: Option<IsolationLevel>,
    read_only: Option<bool>,
}

fn txn_chars(modes: &[TransactionMode]) -> Result<TxnChars> {
    let mut isolation = None;
    let mut read_only = None;
    for mode in modes {
        match mode {
            TransactionMode::IsolationLevel(TransactionIsolationLevel::ReadCommitted) => {
                isolation = Some(IsolationLevel::ReadCommitted);
            }
            TransactionMode::IsolationLevel(TransactionIsolationLevel::RepeatableRead) => {
                isolation = Some(IsolationLevel::RepeatableRead);
            }
            TransactionMode::IsolationLevel(TransactionIsolationLevel::Serializable) => {
                // MVB: accept SERIALIZABLE; session maps to RR semantics.
                isolation = Some(IsolationLevel::Serializable);
            }
            TransactionMode::IsolationLevel(other) => {
                return Err(Error::unsupported(format!("ISOLATION LEVEL {other}")));
            }
            TransactionMode::AccessMode(TransactionAccessMode::ReadOnly) => {
                read_only = Some(true);
            }
            TransactionMode::AccessMode(TransactionAccessMode::ReadWrite) => {
                read_only = Some(false);
            }
        }
    }
    Ok(TxnChars {
        isolation,
        read_only,
    })
}

/// sqlparser-rs accepts `FORMAT JSON`, not TiDB `FORMAT = 'dot'`.
/// Returns rewritten SQL plus per-EXPLAIN format overrides (`brief` → Brief).
/// Also rewrites TiDB `DESC[RIBE] FORMAT=…` to `EXPLAIN FORMAT=…` (sqlparser
/// otherwise treats DESC FORMAT as DESCRIBE TABLE with a fileformat).
fn rewrite_explain_format(sql: &str) -> (String, Vec<Option<ExplainFormat>>) {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut formats = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        // Never rewrite inside quoted identifiers or string literals
        // (`` `a-explain-b` `` must keep its lowercase `explain`). Comments
        // are opaque too: an apostrophe in `supplier's` must not start a
        // string literal that swallows the following EXPLAIN FORMAT clause.
        if matches!(bytes[i], b'`' | b'\'' | b'"') {
            let end = skip_quoted(bytes, i);
            out.push_str(&sql[i..end]);
            i = end;
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let mut end = i + 2;
            while end + 1 < bytes.len() && !(bytes[end] == b'*' && bytes[end + 1] == b'/') {
                end += 1;
            }
            end = (end + 2).min(bytes.len());
            out.push_str(&sql[i..end]);
            i = end;
            continue;
        }
        if bytes[i] == b'#'
            || (bytes[i] == b'-'
                && i + 1 < bytes.len()
                && bytes[i + 1] == b'-'
                && (i + 2 >= bytes.len()
                    || bytes[i + 2].is_ascii_whitespace()
                    || bytes[i + 2] == b'\n'))
        {
            let mut end = i;
            while end < bytes.len() && bytes[end] != b'\n' {
                end += 1;
            }
            out.push_str(&sql[i..end]);
            i = end;
            continue;
        }
        let explain_kw = if keyword_at(bytes, i, "EXPLAIN") {
            Some("EXPLAIN")
        } else if keyword_at(bytes, i, "DESCRIBE") {
            Some("DESCRIBE")
        } else if keyword_at(bytes, i, "DESC") {
            Some("DESC")
        } else {
            None
        };
        if let Some(kw) = explain_kw {
            let after_kw = skip_ws(bytes, i + kw.len());
            let is_desc_alias = kw != "EXPLAIN";
            // DESC[RIBE] without FORMAT stays table describe — do not rewrite.
            if is_desc_alias && !keyword_at(bytes, after_kw, "FORMAT") {
                out.push_str(&sql[i..i + kw.len()]);
                i += kw.len();
                continue;
            }
            // TiDB: DESC FORMAT=… SELECT → EXPLAIN FORMAT=…
            out.push_str("EXPLAIN");
            i += kw.len();
            let after = skip_ws(bytes, i);
            if keyword_at(bytes, after, "ANALYZE") {
                out.push_str(&sql[i..after + "ANALYZE".len()]);
                i = after + "ANALYZE".len();
            }
            let fmt = skip_ws(bytes, i);
            if keyword_at(bytes, fmt, "FORMAT") {
                let after_fmt = skip_ws(bytes, fmt + "FORMAT".len());
                let value_at = if after_fmt < bytes.len() && bytes[after_fmt] == b'=' {
                    skip_ws(bytes, after_fmt + 1)
                } else {
                    after_fmt
                };
                let (value, end) = take_explain_format(bytes, value_at);
                out.push_str(&sql[i..fmt]);
                match map_explain_format_kw(&value) {
                    ExplainFormatRewrite::Strip(override_fmt) => {
                        formats.push(override_fmt);
                    }
                    ExplainFormatRewrite::Keyword(kw) => {
                        formats.push(None);
                        out.push_str("FORMAT ");
                        out.push_str(kw);
                        out.push(' ');
                    }
                    ExplainFormatRewrite::Keep => {
                        formats.push(None);
                        out.push_str(&sql[fmt..end]);
                    }
                }
                i = end;
                continue;
            }
            formats.push(None);
            continue;
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, formats)
}

fn take_explain_format(bytes: &[u8], i: usize) -> (String, usize) {
    if i >= bytes.len() {
        return (String::new(), i);
    }
    let quote = bytes[i];
    if quote == b'\'' || quote == b'"' {
        // MySQL escapes a quote by doubling it (`'SELECT ''x'''`), so a naive
        // first-quote scan truncates the value (`PREPARE s FROM 'SELECT ''a'''`
        // must keep `SELECT 'a'`, not `SELECT `).
        let mut raw = Vec::new();
        let mut j = i + 1;
        while j < bytes.len() {
            if bytes[j] == b'\\' && j + 1 < bytes.len() {
                // MySQL backslash escapes in string literals (`"\n"`, `\'`,
                // `\\`, …); a prepared SQL body relies on them for newlines.
                let escaped = match bytes[j + 1] {
                    b'n' => b'\n',
                    b't' => b'\t',
                    b'r' => b'\r',
                    b'0' => 0,
                    b'b' => 0x08,
                    b'Z' => 0x1a,
                    other => other,
                };
                raw.push(escaped);
                j += 2;
                continue;
            }
            if bytes[j] == quote {
                if j + 1 < bytes.len() && bytes[j + 1] == quote {
                    raw.push(quote);
                    j += 2;
                    continue;
                }
                break;
            }
            raw.push(bytes[j]);
            j += 1;
        }
        let value = String::from_utf8_lossy(&raw).into_owned();
        let end = if j < bytes.len() { j + 1 } else { j };
        return (value, end);
    }
    let mut j = i;
    while j < bytes.len() && is_ident_byte(bytes[j]) {
        j += 1;
    }
    (String::from_utf8_lossy(&bytes[i..j]).into_owned(), j)
}

enum ExplainFormatRewrite {
    /// Drop FORMAT clause; optional SealDB format override (e.g. Brief).
    Strip(Option<ExplainFormat>),
    Keyword(&'static str),
    Keep,
}

fn map_explain_format_kw(value: &str) -> ExplainFormatRewrite {
    match value.to_ascii_lowercase().as_str() {
        "brief" => ExplainFormatRewrite::Strip(Some(ExplainFormat::Brief)),
        // TiDB renders plan_cache output as the row format and reports the
        // cache decision through warnings / `@@last_plan_from_cache`.
        "plan_cache" => ExplainFormatRewrite::Strip(Some(ExplainFormat::PlanCache)),
        "hint" => ExplainFormatRewrite::Strip(Some(ExplainFormat::Hint)),
        "verbose" => ExplainFormatRewrite::Strip(Some(ExplainFormat::Verbose)),
        "binary" => ExplainFormatRewrite::Strip(Some(ExplainFormat::Binary)),
        "tidb_json" => ExplainFormatRewrite::Strip(Some(ExplainFormat::TidbJson)),
        "cost_trace" => ExplainFormatRewrite::Strip(Some(ExplainFormat::CostTrace)),
        "true_card_cost" => ExplainFormatRewrite::Strip(Some(ExplainFormat::TrueCardCost)),
        "row" | "traditional" | "text" | "tree" => {
            ExplainFormatRewrite::Strip(Some(ExplainFormat::Row))
        }
        "json" => ExplainFormatRewrite::Keyword("JSON"),
        "dot" | "graphviz" => ExplainFormatRewrite::Keyword("GRAPHVIZ"),
        _ => ExplainFormatRewrite::Keep,
    }
}

fn lower_explain_format(
    verbose: bool,
    format: Option<&AnalyzeFormatKind>,
) -> Result<ExplainFormat> {
    let _ = verbose;
    match format {
        None => Ok(ExplainFormat::Row),
        Some(AnalyzeFormatKind::Keyword(fmt) | AnalyzeFormatKind::Assignment(fmt)) => match fmt {
            AnalyzeFormat::JSON => Ok(ExplainFormat::Json),
            AnalyzeFormat::GRAPHVIZ => Ok(ExplainFormat::Dot),
            AnalyzeFormat::TEXT | AnalyzeFormat::TRADITIONAL | AnalyzeFormat::TREE => {
                Ok(ExplainFormat::Row)
            }
        },
    }
}

#[derive(Clone, Debug)]
enum AlterPartOp {
    Add {
        defs: Vec<PartitionDef>,
        count: Option<u64>,
    },
    Repartition {
        option: PartitionOption,
        update_indexes: Vec<IndexUpdate>,
    },
    Drop {
        if_exists: bool,
        names: Vec<String>,
    },
    Exchange {
        partition: String,
        table: TableName,
    },
    Options(Vec<(String, String)>),
    /// `TTL = …` / `TTL_ENABLE = …` / `TTL_JOB_INTERVAL = …` / `REMOVE TTL`.
    Ttl(AlterTableSpec),
    /// `[PARTITION p] ATTRIBUTES [=] '<key=value>'` / `DEFAULT`.
    Attributes {
        partition: Option<String>,
        attributes: Option<String>,
    },
    /// `AFFINITY [=] '<table|partition|none|>'`.
    Affinity(String),
    /// `[PARTITION p] PLACEMENT POLICY [=] name|DEFAULT`.
    PlacementPolicy {
        partition: Option<String>,
        policy: Option<String>,
    },
    /// CHECK/OPTIMIZE/REPAIR/REBUILD/IMPORT/DISCARD PARTITION → DDL 8200.
    Unsupported(String),
    /// `FIRST PARTITION LESS THAN (bound)`.
    FirstPartition(String),
    /// `LAST PARTITION LESS THAN (bound)`.
    LastPartition(String),
    /// `MERGE FIRST PARTITION LESS THAN (bound)`.
    MergeFirstPartition(String),
    /// `SPLIT MAXVALUE PARTITION LESS THAN (bound)`.
    SplitMaxvaluePartition(String),
    /// `REMOVE PARTITIONING`.
    RemovePartitioning,
    /// `REORGANIZE PARTITION … INTO (…)`.
    ReorganizePartition {
        names: Vec<String>,
        defs: Vec<PartitionDef>,
    },
    /// `COALESCE PARTITION n`.
    CoalescePartition(u64),
    /// `TRUNCATE PARTITION p0, p1`.
    TruncatePartition(Vec<String>),
    /// `CACHE` / `NOCACHE` (sqlparser has no cached-table grammar).
    Cache(bool),
    /// `CONVERT TO CHARACTER SET <charset> [COLLATE <collation>]`.
    ConvertCharset {
        charset: String,
        collate: Option<String>,
    },
    /// `[WITH|WITHOUT] VALIDATION` (accepted, then warned as 8200).
    Validation {
        with: bool,
    },
    /// `ORDER BY <cols>` — a no-op in TiDB (with a warning when the table has
    /// a clustered index); sqlparser has no grammar for it.
    OrderBy,
    /// `ANALYZE PARTITION p0, p1` — accepted by TiDB as a no-op.
    AnalyzePartition(Vec<String>),
}

/// `ALTER TABLE` table options TiDB accepts in the spec list
/// (`engine=innodb, ROW_FORMAT=DYNAMIC, …`); sqlparser only knows DDL ops.
const ALTER_TABLE_OPTION_KEYWORDS: &[&str] = &[
    "ENGINE",
    "ROW_FORMAT",
    "CHARSET",
    "COLLATE",
    "AUTO_INCREMENT",
    "COMMENT",
    "COMPRESSION",
    "AVG_ROW_LENGTH",
    "CHECKSUM",
    "DELAY_KEY_WRITE",
    "STATS_PERSISTENT",
    "STATS_AUTO_RECALC",
    "PACK_KEYS",
    "PASSWORD",
    "ENCRYPTION",
    "INSERT_METHOD",
    "UNION",
    "KEY_BLOCK_SIZE",
    "MAX_ROWS",
    "MIN_ROWS",
    "SECONDARY_ENGINE",
    "SHARD_ROW_ID_BITS",
    "PRE_SPLIT_REGIONS",
    "AUTO_ID_CACHE",
    "AUTO_RANDOM_BASE",
    "TIFLASH_REPLICA",
];

/// Parse a raw `ALTER TABLE` spec list consisting only of table options:
/// `engine=innodb, ROW_FORMAT=DYNAMIC`. Returns `None` when any part is not a
/// known option assignment, so real DDL specs are left to sqlparser.
fn parse_alter_table_options(body: &str) -> Option<Vec<(String, String)>> {
    let mut options = Vec::new();
    for raw in split_defs(body) {
        let mut rest = raw.trim();
        if rest.is_empty() {
            return None;
        }
        // TiDB's `AlterTableOptionList` allows several space-separated options
        // (`COLLATE a CHARSET b CHARSET c COLLATE d`), so keep consuming until
        // the item is exhausted.
        loop {
            // `DEFAULT COLLATE x` / `DEFAULT CHARSET x` — the leading DEFAULT is
            // noise in the option list.
            rest = if keyword_at(rest.as_bytes(), 0, "DEFAULT") {
                rest["DEFAULT".len()..].trim_start()
            } else {
                rest
            };
            let item_bytes = rest.as_bytes();
            let name_end = skip_ident_or_quoted(item_bytes, skip_ws(item_bytes, 0));
            let mut name = rest[..name_end].trim().trim_matches('`').to_string();
            let mut j = skip_ws(item_bytes, name_end);
            // `CHARSET x` is rewritten to `CHARACTER SET x` before this pass.
            if name.eq_ignore_ascii_case("CHARACTER") {
                let set_at = skip_ws(item_bytes, j);
                if set_at < item_bytes.len() && keyword_at(item_bytes, set_at, "SET") {
                    name = "CHARSET".to_string();
                    j = skip_ws(item_bytes, set_at + "SET".len());
                }
            }
            if !ALTER_TABLE_OPTION_KEYWORDS
                .iter()
                .any(|kw| kw.eq_ignore_ascii_case(&name))
            {
                return None;
            }
            if j < item_bytes.len() && item_bytes[j] == b'=' {
                j = skip_ws(item_bytes, j + 1);
            }
            let (value, consumed) = alter_table_option_value(&rest[j..])?;
            options.push((name.to_ascii_uppercase(), value));
            let tail = rest[j + consumed..].trim_start();
            if tail.is_empty() {
                break;
            }
            rest = tail;
        }
    }
    (!options.is_empty()).then_some(options)
}

/// Read one option value: a quoted string, a parenthesised list, or a single
/// bare word (the charset/collation names, `ENGINE=InnoDB`, …). Returns the
/// value and how many bytes of `rest` it used.
fn alter_table_option_value(rest: &str) -> Option<(String, usize)> {
    let bytes = rest.as_bytes();
    let first = *bytes.first()?;
    if first == b'\'' || first == b'"' || first == b'`' {
        let mut i = 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' && first != b'`' {
                i += 2;
                continue;
            }
            if bytes[i] == first {
                // A doubled quote is an escaped quote.
                if i + 1 < bytes.len() && bytes[i + 1] == first {
                    i += 2;
                    continue;
                }
                let value = rest[..=i].to_string();
                return Some((value, i + 1));
            }
            i += 1;
        }
        return None;
    }
    if first == b'(' {
        let mut depth = 0usize;
        let mut i = 0;
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == b'\\' && q != b'`' {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            match b {
                b'\'' | b'"' | b'`' => quote = Some(b),
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((rest[..=i].to_string(), i + 1));
                    }
                }
                _ => {}
            }
            i += 1;
        }
        return None;
    }
    let mut i = 0;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let value = rest[..i].to_string();
    (!value.is_empty()).then_some((value, i))
}

/// sqlparser MySQL dialect rejects `ADD/DROP PARTITION`; strip and re-attach.
fn extract_alter_partitions(sql: &str) -> Result<(String, Vec<Option<AlterPartOp>>)> {
    let bytes = sql.as_bytes();
    let mut out = String::new();
    let mut ops = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "ALTER") {
            let after_alter = skip_ws(bytes, i + "ALTER".len());
            if keyword_at(bytes, after_alter, "TABLE") {
                let after_table = skip_ws(bytes, after_alter + "TABLE".len());
                let after_name = skip_ident_or_quoted(bytes, after_table);
                let after_name = if after_name < bytes.len() && bytes[after_name] == b'.' {
                    skip_ident_or_quoted(bytes, skip_ws(bytes, after_name + 1))
                } else {
                    after_name
                };
                let after_name = skip_ws(bytes, after_name);
                // `ALTER TABLE t engine=innodb, ROW_FORMAT=DYNAMIC` — a bare
                // option list sqlparser has no grammar for; keep the options
                // as ignored specs.
                let end = stmt_end(bytes, after_name);
                let body = std::str::from_utf8(&bytes[after_name..end]).unwrap_or_default();
                if let Some(options) = parse_alter_table_options(body) {
                    out.push_str(&sql[i..after_name]);
                    out.push_str("ALGORITHM=DEFAULT");
                    ops.push(Some(AlterPartOp::Options(options)));
                    i = skip_ws(bytes, end);
                    continue;
                }
                // `ALTER TABLE t [WITH|WITHOUT] VALIDATION`: sqlparser has no
                // grammar for the clause, so capture it for the DDL layer.
                if keyword_at(bytes, after_name, "WITH") || keyword_at(bytes, after_name, "WITHOUT")
                {
                    let (kw_len, with) = if keyword_at(bytes, after_name, "WITHOUT") {
                        ("WITHOUT".len(), false)
                    } else {
                        ("WITH".len(), true)
                    };
                    let after_kw = skip_ws(bytes, after_name + kw_len);
                    if keyword_at(bytes, after_kw, "VALIDATION") {
                        let end = stmt_end(bytes, after_kw + "VALIDATION".len());
                        out.push_str(&sql[i..after_name]);
                        out.push_str("ALGORITHM=DEFAULT");
                        ops.push(Some(AlterPartOp::Validation { with }));
                        i = skip_ws(bytes, end);
                        continue;
                    }
                }
                // `ALTER TABLE t ORDER BY <cols>`: sqlparser rejects the
                // clause; TiDB ignores it (warning when clustered).
                if keyword_at(bytes, after_name, "ORDER") {
                    let after_order = skip_ws(bytes, after_name + "ORDER".len());
                    if keyword_at(bytes, after_order, "BY") {
                        let end = stmt_end(bytes, after_order + "BY".len());
                        out.push_str(&sql[i..after_name]);
                        out.push_str("ALGORITHM=DEFAULT");
                        ops.push(Some(AlterPartOp::OrderBy));
                        i = skip_ws(bytes, end);
                        continue;
                    }
                }
                if let Some((partition, attributes, end)) =
                    parse_alter_attributes_spec(bytes, after_name)?
                {
                    out.push_str(&sql[i..after_name]);
                    out.push_str("ALGORITHM=DEFAULT");
                    ops.push(Some(AlterPartOp::Attributes {
                        partition,
                        attributes,
                    }));
                    i = skip_ws(bytes, end);
                    continue;
                }
                // `ALTER TABLE t PARTITION BY ...` — repartitioning has no
                // sqlparser grammar; capture the spec for the DDL layer.
                if keyword_at(bytes, after_name, "PARTITION") {
                    let after_part = skip_ws(bytes, after_name + "PARTITION".len());
                    if keyword_at(bytes, after_part, "BY") {
                        let after_by = skip_ws(bytes, after_part + "BY".len());
                        let (option, spec_end) = parse_partition_by(bytes, after_by)?;
                        // TiDB `... PARTITION BY … UPDATE INDEXES (idx GLOBAL, …)`.
                        let (update_indexes, end) =
                            parse_update_indexes(bytes, skip_ws(bytes, spec_end))?;
                        out.push_str(&sql[i..after_name]);
                        out.push_str("ALGORITHM=DEFAULT");
                        ops.push(Some(AlterPartOp::Repartition {
                            option,
                            update_indexes,
                        }));
                        let _ = end;
                        i = skip_ws(bytes, stmt_end(bytes, after_by));
                        continue;
                    }
                }
                if keyword_at(bytes, after_name, "ADD") {
                    let after_add = skip_ws(bytes, after_name + "ADD".len());
                    if keyword_at(bytes, after_add, "PARTITION") {
                        let after_part = skip_ws(bytes, after_add + "PARTITION".len());
                        if after_part < bytes.len() && bytes[after_part] == b'(' {
                            let close = match matching_paren(bytes, after_part) {
                                Some(close) => close,
                                None => {
                                    // Unbalanced `ADD PARTITION (`: TiDB still
                                    // fails inside the definition list first
                                    // (e.g. an illegal `DEFAULT`), so parse to
                                    // the statement end before rejecting.
                                    let end = stmt_end(bytes, after_part);
                                    let body = std::str::from_utf8(&bytes[after_part + 1..end])
                                        .map_err(|_| {
                                            Error::new(ERR_PARSE_ERROR, "invalid ADD PARTITION")
                                        })?;
                                    parse_add_partition_defs(body, bytes, after_part + 1)?;
                                    return Err(Error::new(
                                        ERR_PARSE_ERROR,
                                        "You have an error in your SQL syntax; check the manual that corresponds to your TiDB version for the right syntax to use near \"ADD PARTITION\"",
                                    ));
                                }
                            };
                            let body = std::str::from_utf8(&bytes[after_part + 1..close]).map_err(
                                |_| Error::new(ERR_PARSE_ERROR, "invalid ADD PARTITION"),
                            )?;
                            let defs = parse_add_partition_defs(body, bytes, after_part + 1)?;
                            out.push_str(&sql[i..after_name]);
                            out.push_str("ALGORITHM=DEFAULT");
                            ops.push(Some(AlterPartOp::Add { defs, count: None }));
                            i = skip_ws(bytes, close + 1);
                            continue;
                        }
                        // `ADD PARTITION PARTITIONS n` (HASH/KEY).
                        if keyword_at(bytes, after_part, "PARTITIONS") {
                            let mut j = skip_ws(bytes, after_part + "PARTITIONS".len());
                            let num_start = j;
                            while j < bytes.len() && bytes[j].is_ascii_digit() {
                                j += 1;
                            }
                            let num = std::str::from_utf8(&bytes[num_start..j])
                                .unwrap_or_default()
                                .parse::<u64>()
                                .map_err(|_| Error::unsupported("ADD PARTITION PARTITIONS"))?;
                            let end = stmt_end(bytes, j);
                            out.push_str(&sql[i..after_name]);
                            out.push_str("ALGORITHM=DEFAULT");
                            ops.push(Some(AlterPartOp::Add {
                                defs: Vec::new(),
                                count: Some(num),
                            }));
                            i = skip_ws(bytes, end);
                            continue;
                        }
                        // `ADD PARTITION;` with no definition list (TiDB 1492).
                        let end = stmt_end(bytes, after_part);
                        out.push_str(&sql[i..after_name]);
                        out.push_str("ALGORITHM=DEFAULT");
                        ops.push(Some(AlterPartOp::Add {
                            defs: Vec::new(),
                            count: None,
                        }));
                        i = skip_ws(bytes, end);
                        continue;
                    }
                }
                // `ALTER TABLE t [PARTITION p] PLACEMENT POLICY [=] name|DEFAULT`.
                {
                    let mut p = after_name;
                    let mut partition = None;
                    if keyword_at(bytes, p, "PARTITION") {
                        let after_part = skip_ws(bytes, p + "PARTITION".len());
                        if keyword_at(bytes, after_part, "BY") {
                            // PARTITION BY is repartitioning, handled below.
                        } else {
                            let (name, next) = read_ident(bytes, after_part);
                            if !name.is_empty() {
                                let next = skip_ws(bytes, next);
                                if keyword_at(bytes, next, "PLACEMENT") {
                                    partition = Some(name);
                                    p = next;
                                }
                            }
                        }
                    }
                    if keyword_at(bytes, p, "PLACEMENT") {
                        let after_pl = skip_ws(bytes, p + "PLACEMENT".len());
                        if keyword_at(bytes, after_pl, "POLICY") {
                            let mut j = skip_ws(bytes, after_pl + "POLICY".len());
                            if j < bytes.len() && bytes[j] == b'=' {
                                j = skip_ws(bytes, j + 1);
                            }
                            let (name, next) =
                                if j < bytes.len() && matches!(bytes[j], b'\'' | b'"') {
                                    let (v, n) = read_sql_string(bytes, j)?;
                                    (v, n)
                                } else {
                                    read_ident(bytes, j)
                                };
                            if !name.is_empty() {
                                let end = stmt_end(bytes, next);
                                let policy = if name.eq_ignore_ascii_case("default") {
                                    None
                                } else {
                                    Some(name)
                                };
                                out.push_str(&sql[i..after_name]);
                                out.push_str("ALGORITHM=DEFAULT");
                                ops.push(Some(AlterPartOp::PlacementPolicy { partition, policy }));
                                i = skip_ws(bytes, end);
                                continue;
                            }
                        }
                    }
                }
                if keyword_at(bytes, after_name, "DROP") {
                    let after_drop = skip_ws(bytes, after_name + "DROP".len());
                    if keyword_at(bytes, after_drop, "PARTITION") {
                        let mut j = skip_ws(bytes, after_drop + "PARTITION".len());
                        let if_exists = if keyword_at(bytes, j, "IF") {
                            let after_if = skip_ws(bytes, j + "IF".len());
                            if keyword_at(bytes, after_if, "EXISTS") {
                                j = skip_ws(bytes, after_if + "EXISTS".len());
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        };
                        let mut names = Vec::new();
                        loop {
                            let (name, next) = read_ident(bytes, j);
                            if name.is_empty() {
                                break;
                            }
                            names.push(name);
                            j = skip_ws(bytes, next);
                            if j < bytes.len() && bytes[j] == b',' {
                                j = skip_ws(bytes, j + 1);
                                continue;
                            }
                            break;
                        }
                        if names.is_empty() {
                            return Err(Error::unsupported("DROP PARTITION without names"));
                        }
                        out.push_str(&sql[i..after_name]);
                        out.push_str("ALGORITHM=DEFAULT");
                        ops.push(Some(AlterPartOp::Drop { if_exists, names }));
                        i = j;
                        continue;
                    }
                }
                if keyword_at(bytes, after_name, "EXCHANGE") {
                    let after_exchange = skip_ws(bytes, after_name + "EXCHANGE".len());
                    if keyword_at(bytes, after_exchange, "PARTITION") {
                        let mut j = skip_ws(bytes, after_exchange + "PARTITION".len());
                        let (partition, next) = read_ident(bytes, j);
                        if partition.is_empty() {
                            return Err(Error::unsupported("EXCHANGE PARTITION without name"));
                        }
                        j = skip_ws(bytes, next);
                        if !keyword_at(bytes, j, "WITH") {
                            return Err(Error::unsupported("EXCHANGE PARTITION WITHOUT WITH"));
                        }
                        j = skip_ws(bytes, j + "WITH".len());
                        if !keyword_at(bytes, j, "TABLE") {
                            return Err(Error::unsupported("EXCHANGE PARTITION without TABLE"));
                        }
                        j = skip_ws(bytes, j + "TABLE".len());
                        let (first, next) = read_ident(bytes, j);
                        if first.is_empty() {
                            return Err(Error::unsupported("EXCHANGE PARTITION without table"));
                        }
                        let mut table = TableName::new(None, first);
                        j = skip_ws(bytes, next);
                        if j < bytes.len() && bytes[j] == b'.' {
                            let (second, next) = read_ident(bytes, skip_ws(bytes, j + 1));
                            table = TableName::new(Some(table.name), second);
                            j = next;
                        }
                        j = skip_ws(bytes, j);
                        // Optional `WITH VALIDATION` / `WITHOUT VALIDATION`.
                        if keyword_at(bytes, j, "WITH") || keyword_at(bytes, j, "WITHOUT") {
                            let kw_len = if keyword_at(bytes, j, "WITHOUT") {
                                "WITHOUT".len()
                            } else {
                                "WITH".len()
                            };
                            let after_kw = skip_ws(bytes, j + kw_len);
                            if keyword_at(bytes, after_kw, "VALIDATION") {
                                j = skip_ws(bytes, after_kw + "VALIDATION".len());
                            }
                        }
                        let end = stmt_end(bytes, j);
                        out.push_str(&sql[i..after_name]);
                        out.push_str("ALGORITHM=DEFAULT");
                        ops.push(Some(AlterPartOp::Exchange { partition, table }));
                        i = skip_ws(bytes, end);
                        continue;
                    }
                }
                if let Some((spec, end)) = parse_alter_ttl_spec(bytes, sql, after_name)? {
                    out.push_str(&sql[i..after_name]);
                    out.push_str("ALGORITHM=DEFAULT");
                    ops.push(Some(AlterPartOp::Ttl(spec)));
                    i = skip_ws(bytes, end);
                    continue;
                }
                // `ALTER TABLE t AFFINITY [=] 'table'|'partition'|'none'|''`.
                if keyword_at(bytes, after_name, "AFFINITY") {
                    let mut j = skip_ws(bytes, after_name + "AFFINITY".len());
                    if j < bytes.len() && bytes[j] == b'=' {
                        j = skip_ws(bytes, j + 1);
                    }
                    if j < bytes.len() && matches!(bytes[j], b'\'' | b'"') {
                        let (value, next) = read_sql_string(bytes, j)?;
                        out.push_str(&sql[i..after_name]);
                        out.push_str("ALGORITHM=DEFAULT");
                        ops.push(Some(AlterPartOp::Affinity(value)));
                        i = skip_ws(bytes, next);
                        continue;
                    }
                }
                // `ALTER TABLE t REORGANIZE PARTITION p0, p1 INTO (...)`.
                if keyword_at(bytes, after_name, "REORGANIZE")
                    && keyword_at(
                        bytes,
                        skip_ws(bytes, after_name + "REORGANIZE".len()),
                        "PARTITION",
                    )
                {
                    let mut j = skip_ws(bytes, after_name + "REORGANIZE".len());
                    j = skip_ws(bytes, j + "PARTITION".len());
                    let mut names = Vec::new();
                    loop {
                        let (name, next) = read_ident(bytes, j);
                        if name.is_empty() {
                            break;
                        }
                        names.push(name);
                        j = skip_ws(bytes, next);
                        if j < bytes.len() && bytes[j] == b',' {
                            j = skip_ws(bytes, j + 1);
                            continue;
                        }
                        break;
                    }
                    if !keyword_at(bytes, j, "INTO") {
                        // TiDB parses the spec and the DDL reports 8200 for
                        // tables whose partition type cannot be reorganized.
                        return Err(Error::new(
                            sealdb_errno::ERR_UNSUPPORTED_DDL_OPERATION,
                            "Unsupported reorganize partition",
                        ));
                    }
                    j = skip_ws(bytes, j + "INTO".len());
                    if j >= bytes.len() || bytes[j] != b'(' {
                        return Err(Error::unsupported("REORGANIZE PARTITION INTO list"));
                    }
                    let close = matching_paren(bytes, j)
                        .ok_or_else(|| Error::unsupported("REORGANIZE PARTITION INTO list"))?;
                    let body = &sql[j + 1..close];
                    // INTO may hold LIST or RANGE defs; try LIST first (VALUES IN /
                    // DEFAULT), then RANGE (VALUES LESS THAN).
                    let defs = match parse_add_partition_defs(body, bytes, j + 1) {
                        Ok(defs) => defs,
                        Err(_) => parse_range_defs(body, bytes, j + 1)?,
                    };
                    let end = stmt_end(bytes, close + 1);
                    out.push_str(&sql[i..after_name]);
                    out.push_str("ALGORITHM=DEFAULT");
                    ops.push(Some(AlterPartOp::ReorganizePartition { names, defs }));
                    i = skip_ws(bytes, end);
                    continue;
                }
                // `ALTER TABLE t TRUNCATE PARTITION p0[, p1]`.
                if keyword_at(bytes, after_name, "TRUNCATE") {
                    let after_truncate = skip_ws(bytes, after_name + "TRUNCATE".len());
                    if keyword_at(bytes, after_truncate, "PARTITION") {
                        let mut j = skip_ws(bytes, after_truncate + "PARTITION".len());
                        let mut names = Vec::new();
                        loop {
                            let (name, next) = read_ident(bytes, j);
                            if name.is_empty() {
                                break;
                            }
                            names.push(name);
                            j = skip_ws(bytes, next);
                            if j < bytes.len() && bytes[j] == b',' {
                                j = skip_ws(bytes, j + 1);
                                continue;
                            }
                            break;
                        }
                        if names.is_empty() {
                            return Err(Error::unsupported("TRUNCATE PARTITION without names"));
                        }
                        let end = stmt_end(bytes, j);
                        out.push_str(&sql[i..after_name]);
                        out.push_str("ALGORITHM=DEFAULT");
                        ops.push(Some(AlterPartOp::TruncatePartition(names)));
                        i = skip_ws(bytes, end);
                        continue;
                    }
                }
                // `ALTER TABLE t REMOVE PARTITIONING`.
                if keyword_at(bytes, after_name, "REMOVE")
                    && keyword_at(
                        bytes,
                        skip_ws(bytes, after_name + "REMOVE".len()),
                        "PARTITIONING",
                    )
                {
                    let end = stmt_end(bytes, after_name);
                    out.push_str(&sql[i..after_name]);
                    out.push_str("ALGORITHM=DEFAULT");
                    ops.push(Some(AlterPartOp::RemovePartitioning));
                    i = skip_ws(bytes, end);
                    continue;
                }
                // `ALTER TABLE t COALESCE PARTITION n`.
                if keyword_at(bytes, after_name, "COALESCE")
                    && keyword_at(
                        bytes,
                        skip_ws(bytes, after_name + "COALESCE".len()),
                        "PARTITION",
                    )
                {
                    let mut j = skip_ws(bytes, after_name + "COALESCE".len());
                    j = skip_ws(bytes, j + "PARTITION".len());
                    let num_start = j;
                    while j < bytes.len() && bytes[j].is_ascii_digit() {
                        j += 1;
                    }
                    let num = std::str::from_utf8(&bytes[num_start..j])
                        .unwrap_or_default()
                        .parse::<u64>()
                        .map_err(|_| Error::unsupported("COALESCE PARTITION count"))?;
                    let end = stmt_end(bytes, j);
                    out.push_str(&sql[i..after_name]);
                    out.push_str("ALGORITHM=DEFAULT");
                    ops.push(Some(AlterPartOp::CoalescePartition(num)));
                    i = skip_ws(bytes, end);
                    continue;
                }
                // `ALTER TABLE t ANALYZE PARTITION p0[, p1]`: TiDB accepts the
                // statement and treats it as a no-op.
                if keyword_at(bytes, after_name, "ANALYZE") {
                    let after_analyze = skip_ws(bytes, after_name + "ANALYZE".len());
                    if keyword_at(bytes, after_analyze, "PARTITION") {
                        let mut j = skip_ws(bytes, after_analyze + "PARTITION".len());
                        let mut names = Vec::new();
                        loop {
                            let (name, next) = read_ident(bytes, j);
                            if name.is_empty() {
                                break;
                            }
                            names.push(name);
                            j = skip_ws(bytes, next);
                            if j < bytes.len() && bytes[j] == b',' {
                                j = skip_ws(bytes, j + 1);
                                continue;
                            }
                            break;
                        }
                        let end = stmt_end(bytes, j);
                        out.push_str(&sql[i..after_name]);
                        out.push_str("ALGORITHM=DEFAULT");
                        ops.push(Some(AlterPartOp::AnalyzePartition(names)));
                        i = skip_ws(bytes, end);
                        continue;
                    }
                }
                // Unsupported partition maintenance → DDL 8200.
                for (kw, msg) in [
                    ("CHECK", "check partition"),
                    ("OPTIMIZE", "optimize partition"),
                    ("REPAIR", "repair partition"),
                    ("REBUILD", "rebuild partition"),
                    ("IMPORT", "Unsupported/unknown ALTER TABLE specification"),
                    ("DISCARD", "Unsupported/unknown ALTER TABLE specification"),
                ] {
                    if keyword_at(bytes, after_name, kw) {
                        let after_kw = skip_ws(bytes, after_name + kw.len());
                        if keyword_at(bytes, after_kw, "PARTITION") {
                            let end = stmt_end(bytes, after_name);
                            out.push_str(&sql[i..after_name]);
                            out.push_str("ALGORITHM=DEFAULT");
                            ops.push(Some(AlterPartOp::Unsupported(msg.to_string())));
                            i = skip_ws(bytes, end);
                            break;
                        }
                    }
                }
                if matches!(ops.last(), Some(Some(AlterPartOp::Unsupported(_)))) {
                    continue;
                }
                // INTERVAL ALTER: FIRST/LAST/MERGE FIRST/SPLIT MAXVALUE PARTITION.
                if let Some((op, end)) = parse_interval_alter(bytes, after_name)? {
                    out.push_str(&sql[i..after_name]);
                    out.push_str("ALGORITHM=DEFAULT");
                    ops.push(Some(op));
                    i = skip_ws(bytes, end);
                    continue;
                }
                // `ALTER TABLE t CACHE` / `NOCACHE` — cached-table toggle,
                // which sqlparser has no grammar for.
                if keyword_at(bytes, after_name, "CACHE")
                    || keyword_at(bytes, after_name, "NOCACHE")
                {
                    let cached = keyword_at(bytes, after_name, "CACHE");
                    let kw_len = if cached {
                        "CACHE".len()
                    } else {
                        "NOCACHE".len()
                    };
                    let end = stmt_end(bytes, after_name + kw_len);
                    if skip_ws(bytes, after_name + kw_len) == end {
                        out.push_str(&sql[i..after_name]);
                        out.push_str("ALGORITHM=DEFAULT");
                        ops.push(Some(AlterPartOp::Cache(cached)));
                        i = skip_ws(bytes, end);
                        continue;
                    }
                }
                // `ALTER TABLE t CONVERT TO CHARACTER SET <cs> [COLLATE <coll>]`
                // — sqlparser has no `CONVERT TO` grammar.
                if keyword_at(bytes, after_name, "CONVERT") {
                    let after_convert = skip_ws(bytes, after_name + "CONVERT".len());
                    if keyword_at(bytes, after_convert, "TO") {
                        let mut j = skip_ws(bytes, after_convert + "TO".len());
                        if keyword_at(bytes, j, "CHARACTER") {
                            j = skip_ws(bytes, j + "CHARACTER".len());
                            if keyword_at(bytes, j, "SET") {
                                j = skip_ws(bytes, j + "SET".len());
                            }
                        } else if keyword_at(bytes, j, "CHARSET") {
                            j = skip_ws(bytes, j + "CHARSET".len());
                        }
                        let (charset, next) = read_ident(bytes, j);
                        if !charset.is_empty() {
                            if !crate::charset::is_supported_charset(&charset) {
                                return Err(Error::new(
                                    ERR_UNKNOWN_CHARACTER_SET,
                                    format!("Unknown character set: '{charset}'"),
                                ));
                            }
                            let mut collate = None;
                            let mut k = skip_ws(bytes, next);
                            if keyword_at(bytes, k, "COLLATE") {
                                let (name, after) =
                                    read_ident(bytes, skip_ws(bytes, k + "COLLATE".len()));
                                if !name.is_empty() {
                                    if let Some(err) =
                                        crate::charset::collation_validation_error(&name)
                                    {
                                        return Err(err);
                                    }
                                    collate = Some(name);
                                    k = after;
                                }
                            }
                            let end = stmt_end(bytes, k);
                            out.push_str(&sql[i..after_name]);
                            out.push_str("ALGORITHM=DEFAULT");
                            ops.push(Some(AlterPartOp::ConvertCharset {
                                charset: charset.to_ascii_lowercase(),
                                collate,
                            }));
                            i = skip_ws(bytes, end);
                            continue;
                        }
                    }
                }
                // Non-partition ALTER TABLE — still consume one alter slot as None.
                ops.push(None);
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    Ok((out, ops))
}

/// `(partition, attributes, end offset)` of an `ATTRIBUTES` alter spec.
type AlterAttributesSpec = (Option<String>, Option<String>, usize);

/// `ALTER TABLE t [PARTITION p] ATTRIBUTES [=] '<key=value, ...>'|DEFAULT`.
/// Returns the parsed spec or `None` when the spec list does not start with an
/// attributes change.
fn parse_alter_attributes_spec(bytes: &[u8], start: usize) -> Result<Option<AlterAttributesSpec>> {
    let mut p = skip_ws(bytes, start);
    let mut partition = None;
    if keyword_at(bytes, p, "PARTITION") {
        let (name, next) = read_ident(bytes, skip_ws(bytes, p + "PARTITION".len()));
        if name.is_empty() {
            return Ok(None);
        }
        partition = Some(name);
        p = skip_ws(bytes, next);
    }
    if !keyword_at(bytes, p, "ATTRIBUTES") {
        return Ok(None);
    }
    let mut j = skip_ws(bytes, p + "ATTRIBUTES".len());
    if j < bytes.len() && bytes[j] == b'=' {
        j = skip_ws(bytes, j + 1);
    }
    if keyword_at(bytes, j, "DEFAULT") {
        return Ok(Some((partition, None, j + "DEFAULT".len())));
    }
    let (value, end) = read_sql_string(bytes, j)?;
    Ok(Some((partition, Some(value), end)))
}

/// `ALTER TABLE … TTL = <expr>` / `TTL_ENABLE = …` / `TTL_JOB_INTERVAL = …` /
/// `REMOVE TTL`. Returns the spec plus the position right after it, or `None`
/// when the spec list does not start with a TTL change.
fn parse_alter_ttl_spec(
    bytes: &[u8],
    sql: &str,
    start: usize,
) -> Result<Option<(AlterTableSpec, usize)>> {
    let mut p = start;
    let mut expr: Option<String> = None;
    let mut enable: Option<bool> = None;
    let mut interval: Option<String> = None;
    let mut removed = false;
    let mut count = 0usize;
    loop {
        p = skip_ws(bytes, p);
        if p >= bytes.len() || bytes[p] == b';' {
            break;
        }
        if keyword_at(bytes, p, "TTL_ENABLE") || keyword_at(bytes, p, "TTL_JOB_INTERVAL") {
            let is_enable = keyword_at(bytes, p, "TTL_ENABLE");
            let kw_len = if is_enable {
                "TTL_ENABLE".len()
            } else {
                "TTL_JOB_INTERVAL".len()
            };
            let after = skip_ws(bytes, p + kw_len);
            if after >= bytes.len() || bytes[after] != b'=' {
                break;
            }
            let (value, next) = read_ttl_option_value(sql, bytes, skip_ws(bytes, after + 1));
            if is_enable {
                enable = Some(value.eq_ignore_ascii_case("on") || value == "1");
            } else {
                interval = Some(value);
            }
            count += 1;
            p = skip_ws(bytes, next);
        } else if keyword_at(bytes, p, "TTL") {
            let after = skip_ws(bytes, p + "TTL".len());
            if after >= bytes.len() || bytes[after] != b'=' {
                break;
            }
            let expr_start = skip_ws(bytes, after + 1);
            let expr_end = scan_ttl_expr_end(bytes, expr_start);
            expr = Some(normalize_ttl_expr(sql[expr_start..expr_end].trim()));
            count += 1;
            p = skip_ws(bytes, expr_end);
        } else if keyword_at(bytes, p, "REMOVE") {
            let after = skip_ws(bytes, p + "REMOVE".len());
            if !keyword_at(bytes, after, "TTL") {
                break;
            }
            removed = true;
            count += 1;
            p = skip_ws(bytes, after + "TTL".len());
        } else {
            break;
        }
        if p < bytes.len() && bytes[p] == b',' {
            p += 1;
        }
    }
    if count == 0 {
        return Ok(None);
    }
    let rest = skip_ws(bytes, p);
    if count > 1 || (rest < bytes.len() && bytes[rest] != b';') {
        return Err(Error::new(
            ERR_TTL_MULTI_SCHEMA_CHANGE,
            "Unsupported multi schema change for alter table ttl",
        ));
    }
    if removed {
        return Ok(Some((AlterTableSpec::RemoveTtl, rest)));
    }
    Ok(Some((
        AlterTableSpec::SetTtl {
            expr,
            enable,
            job_interval: interval,
        },
        rest,
    )))
}

/// Parse the `COMMENT [=] 'text'` / `PLACEMENT POLICY [=] name` options that
/// may trail a partition definition's bound clause. `i` is the index just past
/// the bound (and any stripped SUBPARTITION list); returns the index after the
/// recognised options.
fn parse_partition_def_options(
    bytes: &[u8],
    mut i: usize,
    def: &mut PartitionDef,
) -> Result<usize> {
    loop {
        i = skip_ws(bytes, i);
        if keyword_at(bytes, i, "COMMENT") {
            i = skip_ws(bytes, i + "COMMENT".len());
            if i < bytes.len() && bytes[i] == b'=' {
                i = skip_ws(bytes, i + 1);
            }
            let (value, next) = read_sql_string(bytes, i)?;
            def.comment = Some(value);
            i = next;
            continue;
        }
        if keyword_at(bytes, i, "PLACEMENT") {
            i = skip_ws(bytes, i + "PLACEMENT".len());
            if !keyword_at(bytes, i, "POLICY") {
                return Err(Error::unsupported("PLACEMENT POLICY"));
            }
            i = skip_ws(bytes, i + "POLICY".len());
            if i < bytes.len() && bytes[i] == b'=' {
                i = skip_ws(bytes, i + 1);
            }
            let (policy, next) = if i < bytes.len() && matches!(bytes[i], b'\'' | b'"') {
                read_sql_string(bytes, i)?
            } else {
                read_ident(bytes, i)
            };
            if policy.is_empty() {
                return Err(Error::unsupported("PLACEMENT POLICY"));
            }
            def.placement_policy = Some(policy);
            i = next;
            continue;
        }
        break;
    }
    Ok(i)
}

fn parse_add_partition_defs(body: &str, sql: &[u8], body_abs: usize) -> Result<Vec<PartitionDef>> {
    let mut defs = Vec::new();
    for (raw_start, raw_end) in split_top_level_ranges(body) {
        let raw = &body[raw_start..raw_end];
        let item = raw.trim();
        if item.is_empty() {
            continue;
        }
        let item_abs = body_abs + raw_start + (raw.len() - raw.trim_start().len());
        let bytes = item.as_bytes();
        let mut i = skip_ws(bytes, 0);
        if !keyword_at(bytes, i, "PARTITION") {
            return Err(Error::unsupported("ADD PARTITION item"));
        }
        i = skip_ws(bytes, i + "PARTITION".len());
        let name_end = skip_ident_or_quoted(bytes, i);
        let name = item[i..name_end].trim().trim_matches('`').to_string();
        i = skip_ws(bytes, name_end);
        let mut def = PartitionDef::named(name);
        if keyword_at(bytes, i, "DEFAULT") {
            def.in_values = vec![ListInEntry::Default];
            def.list_default = true;
            i = skip_ws(bytes, i + "DEFAULT".len());
        } else if keyword_at(bytes, i, "HISTORY") {
            // TiDB accepts bare HISTORY; error text says VALUES HISTORY.
            def.values_history = true;
            i = skip_ws(bytes, i + "HISTORY".len());
        } else if keyword_at(bytes, i, "VALUES") {
            i = skip_ws(bytes, i + "VALUES".len());
            if keyword_at(bytes, i, "HISTORY") {
                def.values_history = true;
                i = skip_ws(bytes, i + "HISTORY".len());
            } else if keyword_at(bytes, i, "IN") {
                i = skip_ws(bytes, i + "IN".len());
                if i >= bytes.len() || bytes[i] != b'(' {
                    return Err(Error::unsupported("VALUES IN"));
                }
                let close =
                    matching_paren(bytes, i).ok_or_else(|| Error::unsupported("VALUES IN"))?;
                def.in_values = parse_list_in_values(&item[i + 1..close], sql, item_abs + i + 1)?;
                i = skip_ws(bytes, close + 1);
            } else if keyword_at(bytes, i, "LESS") {
                i = skip_ws(bytes, i + "LESS".len());
                if !keyword_at(bytes, i, "THAN") {
                    return Err(Error::unsupported("VALUES LESS THAN"));
                }
                i = skip_ws(bytes, i + "THAN".len());
                let bounds = parse_less_than_bounds(bytes, i, item, sql, item_abs)?;
                def.less_than = bounds.first().cloned().flatten();
                def.extra_bounds = if bounds.len() > 1 {
                    bounds[1..].to_vec()
                } else {
                    Vec::new()
                };
                i = after_less_than(bytes, i).unwrap_or(i);
            } else {
                return Err(Error::unsupported("ADD PARTITION VALUES"));
            }
        } else if i >= bytes.len()
            || keyword_at(bytes, i, "COMMENT")
            || keyword_at(bytes, i, "PLACEMENT")
        {
            // HASH/KEY named partition: no VALUES, optional COMMENT / PLACEMENT.
            def.missing_bound = true;
        } else {
            return Err(Error::unsupported("ADD PARTITION VALUES"));
        }
        // Optional COMMENT / PLACEMENT POLICY after the bound clause.
        let _ = parse_partition_def_options(bytes, i, &mut def)?;
        defs.push(def);
    }
    if defs.is_empty() {
        return Err(Error::unsupported("ADD PARTITION without definitions"));
    }
    Ok(defs)
}

/// Strip `CHECK (expr) [NOT] ENFORCED` from CREATE TABLE column/table defs and
/// record them for DDL (`TableInfo.checks`). sqlparser has no MySQL CHECK form.
fn extract_create_table_checks(sql: &str) -> Result<(String, Vec<Vec<CheckDef>>)> {
    let bytes = sql.as_bytes();
    let mut out = String::new();
    let mut all_checks = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "CREATE") {
            let after_create = skip_ws(bytes, i + "CREATE".len());
            let mut j = after_create;
            if keyword_at(bytes, j, "GLOBAL") {
                j = skip_ws(bytes, j + "GLOBAL".len());
            }
            if keyword_at(bytes, j, "TEMPORARY") {
                j = skip_ws(bytes, j + "TEMPORARY".len());
            }
            if keyword_at(bytes, j, "TABLE") {
                let end = stmt_end(bytes, i);
                let stmt = &sql[i..end];
                let (stripped, checks) = strip_checks_from_create(stmt);
                all_checks.push(checks);
                out.push_str(&stripped);
                i = end;
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    Ok((out, all_checks))
}

/// Strip `PLACEMENT POLICY [=] 'name'` from CREATE TABLE.
fn extract_create_table_placement(sql: &str) -> Result<(String, Vec<Option<String>>)> {
    let bytes = sql.as_bytes();
    let mut out = String::new();
    let mut policies = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "CREATE") {
            let after_create = skip_ws(bytes, i + "CREATE".len());
            let mut j = after_create;
            if keyword_at(bytes, j, "GLOBAL") {
                j = skip_ws(bytes, j + "GLOBAL".len());
            }
            if keyword_at(bytes, j, "TEMPORARY") {
                j = skip_ws(bytes, j + "TEMPORARY".len());
            }
            if keyword_at(bytes, j, "TABLE") {
                let end = stmt_end(bytes, i);
                let stmt = &sql[i..end];
                let (stripped, policy) = strip_placement_from_create(stmt);
                policies.push(policy);
                out.push_str(&stripped);
                i = end;
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    Ok((out, policies))
}

/// TiDB `CREATE DATABASE db PLACEMENT POLICY p`: sqlparser has no grammar for
/// the option, so drop it (the policy itself has no observable effect here).
fn rewrite_create_database_placement(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(next) = skip_comment_or_literal(bytes, i) {
            out.push_str(&sql[i..next]);
            i = next;
            continue;
        }
        if keyword_at(bytes, i, "CREATE") {
            let after = skip_ws(bytes, i + "CREATE".len());
            if keyword_at(bytes, after, "DATABASE") {
                let end = stmt_end(bytes, i);
                out.push_str(&strip_database_placement(&sql[i..end]));
                i = end;
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn strip_database_placement(stmt: &str) -> String {
    let bytes = stmt.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(next) = skip_comment_or_literal(bytes, i) {
            i = next;
            continue;
        }
        if keyword_at(bytes, i, "PLACEMENT") {
            let after = skip_ws(bytes, i + "PLACEMENT".len());
            if keyword_at(bytes, after, "POLICY") {
                return stmt[..i].trim_end().to_string();
            }
        }
        let ch = stmt[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    stmt.to_string()
}

fn strip_placement_from_create(stmt: &str) -> (String, Option<String>) {
    let bytes = stmt.as_bytes();
    let mut out = String::new();
    let mut policy = None;
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "PLACEMENT") {
            let after = skip_ws(bytes, i + "PLACEMENT".len());
            if keyword_at(bytes, after, "POLICY") {
                let mut j = skip_ws(bytes, after + "POLICY".len());
                if j < bytes.len() && bytes[j] == b'=' {
                    j = skip_ws(bytes, j + 1);
                }
                if j < bytes.len()
                    && (bytes[j] == b'\'' || bytes[j] == b'"')
                    && let Ok((value, next)) = read_sql_string(bytes, j)
                {
                    policy = Some(value);
                    i = next;
                    continue;
                }
                // Unquoted identifier (`placement policy fivereplicas`) — the
                // form TiDB's own tests use.
                let (value, next) = read_ident(bytes, j);
                if !value.is_empty() {
                    policy = Some(value);
                    i = next;
                    continue;
                }
            }
        }
        let ch = stmt[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, policy)
}

/// Keywords that start a table-level constraint inside the column list.
fn starts_table_constraint(word: &str) -> bool {
    [
        "CONSTRAINT",
        "PRIMARY",
        "UNIQUE",
        "KEY",
        "INDEX",
        "FULLTEXT",
        "SPATIAL",
        "FOREIGN",
        "CHECK",
    ]
    .iter()
    .any(|kw| word.eq_ignore_ascii_case(kw))
}

/// Split a CREATE TABLE statement into its column list and the text after it.
fn split_create_column_list(stmt: &str) -> Option<(usize, usize)> {
    let bytes = stmt.as_bytes();
    let mut i = 0;
    // Find the CREATE TABLE head so a leading comment cannot confuse us.
    while i < bytes.len() {
        if keyword_at(bytes, i, "CREATE") {
            let mut j = skip_ws(bytes, i + "CREATE".len());
            if keyword_at(bytes, j, "GLOBAL") {
                j = skip_ws(bytes, j + "GLOBAL".len());
            }
            if keyword_at(bytes, j, "TEMPORARY") {
                j = skip_ws(bytes, j + "TEMPORARY".len());
            }
            if keyword_at(bytes, j, "TABLE") {
                j = skip_ws(bytes, j + "TABLE".len());
                j = skip_create_table_name(bytes, j);
                j = skip_ws(bytes, j);
                if j < bytes.len() && bytes[j] == b'(' {
                    let close = matching_paren(bytes, j)?;
                    return Some((j, close));
                }
                return None;
            }
            return None;
        }
        if skip_comment_or_literal(bytes, i).is_some() {
            i += 1;
            continue;
        }
        let ch = stmt[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    None
}

/// Byte span of a trailing `CONSTRAINT [name]` in `prefix`, if any. Returns the
/// start offset of `CONSTRAINT` and the explicit name (empty when omitted).
fn trailing_constraint(prefix: &str) -> Option<(usize, Option<String>)> {
    let bytes = prefix.as_bytes();
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    if end == 0 {
        return None;
    }
    // Read the last token (an identifier, quoted or bare).
    let (word, token_start) = {
        let mut start = end;
        if bytes[start - 1] == b'`' {
            start -= 1;
            while start > 0 && bytes[start - 1] != b'`' {
                start -= 1;
            }
            start = start.saturating_sub(1);
        } else {
            while start > 0 && is_ident_byte(bytes[start - 1]) {
                start -= 1;
            }
        }
        let word = prefix[start..end].trim_matches('`').to_string();
        (word, start)
    };
    if word.is_empty() {
        return None;
    }
    if word.eq_ignore_ascii_case("CONSTRAINT") {
        return Some((token_start, None));
    }
    let mut before = token_start;
    while before > 0 && bytes[before - 1].is_ascii_whitespace() {
        before -= 1;
    }
    let kw_start = before.saturating_sub("CONSTRAINT".len());
    if before >= "CONSTRAINT".len()
        && prefix[kw_start..before].eq_ignore_ascii_case("CONSTRAINT")
        && (kw_start == 0 || !is_ident_byte(bytes[kw_start - 1]))
    {
        return Some((kw_start, Some(word)));
    }
    None
}

/// Strip every `[CONSTRAINT [name]] CHECK (expr) [NOT] ENFORCED` from one column
/// definition, returning the remaining text and the constraints in order.
fn strip_checks_from_def(def: &str) -> (String, Vec<(Option<String>, String, bool)>) {
    let bytes = def.as_bytes();
    let mut out = String::new();
    let mut checks = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "CHECK") {
            let after = skip_ws(bytes, i + "CHECK".len());
            if after < bytes.len()
                && bytes[after] == b'('
                && let Some(close) = matching_paren(bytes, after)
            {
                let expr = def[after + 1..close].trim().to_string();
                let mut j = skip_ws(bytes, close + 1);
                let mut enforced = true;
                if keyword_at(bytes, j, "NOT") {
                    let after_not = skip_ws(bytes, j + "NOT".len());
                    if keyword_at(bytes, after_not, "ENFORCED") {
                        enforced = false;
                        j = skip_ws(bytes, after_not + "ENFORCED".len());
                    }
                } else if keyword_at(bytes, j, "ENFORCED") {
                    j = skip_ws(bytes, j + "ENFORCED".len());
                }
                // A preceding `CONSTRAINT [name]` belongs to this CHECK.
                let (clause_start, name) = match trailing_constraint(&out) {
                    Some((start, name)) => (start, name),
                    None => (out.len(), None),
                };
                out.truncate(clause_start);
                while out.ends_with([' ', '\t', '\n', '\r']) {
                    out.pop();
                }
                checks.push((name, expr, enforced));
                i = j;
                continue;
            }
        }
        let ch = def[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, checks)
}

/// Leading identifier of a column definition (the column name, unqualified).
fn column_def_name(def: &str) -> Option<String> {
    let bytes = def.as_bytes();
    let mut i = skip_ws(bytes, 0);
    if i >= bytes.len() {
        return None;
    }
    let (mut name, mut next) = read_ident(bytes, i);
    i = skip_ws(bytes, next);
    while i < bytes.len() && bytes[i] == b'.' {
        i = skip_ws(bytes, i + 1);
        let (part, after) = read_ident(bytes, i);
        name = part;
        next = after;
        i = skip_ws(bytes, next);
    }
    let _ = next;
    if name.is_empty() { None } else { Some(name) }
}

/// Byte spans of the top-level comma-separated items (commas excluded).
fn split_top_level_comma_spans(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut i = 0;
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
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                spans.push((start, i));
                start = i + 1;
            }
            _ => {}
        }
        let ch = text[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    spans.push((start, text.len()));
    spans
}

fn strip_checks_from_create(stmt: &str) -> (String, Vec<CheckDef>) {
    let Some((open, close)) = split_create_column_list(stmt) else {
        return (stmt.to_string(), Vec::new());
    };
    let inner = &stmt[open + 1..close];
    let spans = split_top_level_comma_spans(inner);
    let mut kept: Vec<String> = Vec::new();
    let mut checks = Vec::new();
    for (start, end) in spans.iter().copied() {
        let def = &inner[start..end];
        if def.trim().is_empty() {
            continue;
        }
        let first = def
            .trim_start()
            .split(|c: char| c.is_whitespace() || c == '(')
            .next()
            .unwrap_or_default()
            .trim_matches('`')
            .to_string();
        let (remaining, def_checks) = strip_checks_from_def(def);
        let column = if starts_table_constraint(&first) {
            None
        } else {
            column_def_name(remaining.trim())
        };
        for (name, expr, enforced) in def_checks {
            checks.push(CheckDef {
                name: name.filter(|n| !n.is_empty()),
                expr,
                enforced,
                column: column.clone(),
            });
        }
        // A table-level `CHECK`-only definition disappears entirely; keep the
        // surrounding whitespace otherwise so error positions stay intact.
        if !remaining.trim().is_empty() {
            kept.push(remaining);
        }
    }
    if checks.is_empty() && kept.len() == spans.len() {
        return (stmt.to_string(), checks);
    }
    let new_inner = kept.join(",");
    let new_stmt = format!("{}{}{}", &stmt[..open + 1], new_inner, &stmt[close..]);
    (new_stmt, checks)
}

/// sqlparser-rs MySQL dialect does not accept TiDB/MySQL `PARTITION BY`.
/// Strip the clause and re-attach it after lowering, same pattern as
/// `BEGIN PESSIMISTIC`.
/// `(TTL, AFFINITY)` options extracted from each CREATE TABLE.
type CreateTableOptions = (String, Vec<Option<TtlInfo>>, Vec<Option<String>>);

/// Strip `TTL = expr` / `TTL_ENABLE = …` / `TTL_JOB_INTERVAL = …` and
/// `AFFINITY [=] '…'` table options so sqlparser / PARTITION extract see a
/// clean CREATE TABLE (...). One slot per CREATE TABLE. Repeated options keep
/// the last value (TiDB semantics).
fn extract_create_table_ttl(sql: &str) -> Result<CreateTableOptions> {
    let bytes = sql.as_bytes();
    let mut out = String::new();
    let mut ttls = Vec::new();
    let mut affinities = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "CREATE") {
            let mut p = skip_ws(bytes, i + "CREATE".len());
            if keyword_at(bytes, p, "GLOBAL") {
                p = skip_ws(bytes, p + "GLOBAL".len());
            }
            let mut temporary = false;
            if keyword_at(bytes, p, "TEMPORARY") {
                temporary = true;
                p = skip_ws(bytes, p + "TEMPORARY".len());
            }
            if keyword_at(bytes, p, "TABLE") {
                let after_table = skip_ws(bytes, p + "TABLE".len());
                let after_name = skip_ws(bytes, skip_create_table_name(bytes, after_table));
                if after_name < bytes.len()
                    && bytes[after_name] == b'('
                    && let Some(close) = matching_paren(bytes, after_name)
                {
                    out.push_str(&sql[i..close + 1]);
                    let mut ttl: Option<TtlInfo> = None;
                    let mut enable: Option<bool> = None;
                    let mut interval: Option<String> = None;
                    let mut affinity: Option<String> = None;
                    let mut j = close + 1;
                    while j < bytes.len() {
                        if bytes[j].is_ascii_whitespace() {
                            out.push(bytes[j] as char);
                            j += 1;
                            continue;
                        }
                        if bytes[j] == b';' {
                            break;
                        }
                        if keyword_at(bytes, j, "TTL_ENABLE")
                            || keyword_at(bytes, j, "TTL_JOB_INTERVAL")
                        {
                            let is_enable = keyword_at(bytes, j, "TTL_ENABLE");
                            let kw_len = if is_enable {
                                "TTL_ENABLE".len()
                            } else {
                                "TTL_JOB_INTERVAL".len()
                            };
                            let after = skip_ws(bytes, j + kw_len);
                            if after < bytes.len() && bytes[after] == b'=' {
                                let value_start = skip_ws(bytes, after + 1);
                                let (value, next) = read_ttl_option_value(sql, bytes, value_start);
                                if is_enable {
                                    enable = Some(value.eq_ignore_ascii_case("on") || value == "1");
                                } else {
                                    interval = Some(value);
                                }
                                j = next;
                                continue;
                            }
                        }
                        if keyword_at(bytes, j, "TTL") {
                            let after = skip_ws(bytes, j + "TTL".len());
                            if after < bytes.len() && bytes[after] == b'=' {
                                let expr_start = skip_ws(bytes, after + 1);
                                let expr_end = scan_ttl_expr_end(bytes, expr_start);
                                let raw = sql[expr_start..expr_end].trim();
                                ttl = Some(TtlInfo::new(normalize_ttl_expr(raw)));
                                j = skip_ws(bytes, expr_end);
                                continue;
                            }
                        }
                        if keyword_at(bytes, j, "AFFINITY") {
                            let mut k = skip_ws(bytes, j + "AFFINITY".len());
                            if k < bytes.len() && bytes[k] == b'=' {
                                k = skip_ws(bytes, k + 1);
                            }
                            if k < bytes.len() && matches!(bytes[k], b'\'' | b'"') {
                                let (value, next) = read_sql_string(bytes, k)?;
                                affinity = Some(value);
                                j = skip_ws(bytes, next);
                                continue;
                            }
                        }
                        j = copy_sql_token(&mut out, sql, bytes, j);
                    }
                    if ttl.is_none() && (enable.is_some() || interval.is_some()) {
                        let name = if enable.is_some() {
                            "TTL_ENABLE"
                        } else {
                            "TTL_JOB_INTERVAL"
                        };
                        return Err(Error::new(
                            ERR_TTL_NO_CONFIG,
                            format!("Cannot set {name} on a table without TTL config"),
                        ));
                    }
                    if let Some(mut ttl) = ttl {
                        if temporary {
                            return Err(Error::new(
                                ERR_TTL_TEMPORARY_TABLE,
                                "Set TTL for temporary table is not allowed",
                            ));
                        }
                        ttl.enable = enable.unwrap_or(true);
                        ttl.job_interval = interval.unwrap_or_else(|| "1h".to_string());
                        ttls.push(Some(ttl));
                    } else {
                        ttls.push(None);
                    }
                    affinities.push(affinity);
                    i = j;
                    continue;
                }
            }
        }
        out.push(sql[i..].chars().next().unwrap());
        i += sql[i..].chars().next().unwrap().len_utf8();
    }
    Ok((out, ttls, affinities))
}

/// Value of `TTL_ENABLE = …` / `TTL_JOB_INTERVAL = …`: a quoted literal or a
/// bare word. Returns the value and the position right after it.
fn read_ttl_option_value(sql: &str, bytes: &[u8], start: usize) -> (String, usize) {
    if start >= bytes.len() {
        return (String::new(), start);
    }
    if matches!(bytes[start], b'\'' | b'"') {
        let quote = bytes[start];
        let mut end = start + 1;
        while end < bytes.len() && bytes[end] != quote {
            end += 1;
        }
        (
            sql[start + 1..end.min(bytes.len())].to_string(),
            (end + 1).min(bytes.len()),
        )
    } else {
        let mut end = start;
        while end < bytes.len()
            && !bytes[end].is_ascii_whitespace()
            && !matches!(bytes[end], b',' | b';')
        {
            end += 1;
        }
        (sql[start..end].to_string(), end)
    }
}

/// Copy one SQL token (quoted literal, backticked name, word run or single
/// character) starting at `i`. Whitespace is copied by the caller so options
/// stay separated.
fn copy_sql_token(out: &mut String, sql: &str, bytes: &[u8], i: usize) -> usize {
    if matches!(bytes[i], b'\'' | b'"' | b'`') {
        let quote = bytes[i];
        out.push(quote as char);
        let mut j = i + 1;
        while j < bytes.len() {
            let ch = sql[j..].chars().next().expect("sql index in bounds");
            j += ch.len_utf8();
            out.push(ch);
            if ch as u8 == quote {
                break;
            }
        }
        return j;
    }
    if bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$' {
        let mut j = i;
        while j < bytes.len()
            && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'_' | b'$'))
        {
            out.push(bytes[j] as char);
            j += 1;
        }
        return j;
    }
    push_sql_char(out, sql, i)
}

/// End of `TTL = <expr>`: stop before PARTITION / ENGINE / CHARSET / `;`.
fn scan_ttl_expr_end(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    while i < bytes.len() {
        let rest = skip_ws(bytes, i);
        if rest >= bytes.len() || bytes[rest] == b';' || bytes[rest] == b',' {
            return rest.min(bytes.len());
        }
        if keyword_at(bytes, rest, "PARTITION")
            || keyword_at(bytes, rest, "ENGINE")
            || keyword_at(bytes, rest, "DEFAULT")
            || keyword_at(bytes, rest, "CHARSET")
            || keyword_at(bytes, rest, "COLLATE")
            || keyword_at(bytes, rest, "COMMENT")
            || keyword_at(bytes, rest, "TTL_ENABLE")
            || keyword_at(bytes, rest, "TTL_JOB_INTERVAL")
            // Another `TTL = …` clause ends the previous expression (repeated
            // options keep the last value).
            || (keyword_at(bytes, rest, "TTL")
                && bytes
                    .get(skip_ws(bytes, rest + "TTL".len()))
                    .is_some_and(|b| *b == b'='))
        {
            return rest;
        }
        // Advance one token / identifier / number / operator.
        if bytes[rest] == b'`' {
            i = rest + 1;
            while i < bytes.len() && bytes[i] != b'`' {
                i += 1;
            }
            i = i.saturating_add(1);
            continue;
        }
        if bytes[rest].is_ascii_alphanumeric() || bytes[rest] == b'_' {
            i = rest + 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            continue;
        }
        i = rest + 1;
    }
    bytes.len()
}

fn normalize_ttl_expr(raw: &str) -> String {
    // `created_time + interval 1 hour` → `` `created_time` + INTERVAL 1 HOUR ``
    let units = [
        "INTERVAL",
        "YEAR_MONTH",
        "DAY_HOUR",
        "DAY_MINUTE",
        "DAY_SECOND",
        "HOUR_MINUTE",
        "HOUR_SECOND",
        "MINUTE_SECOND",
        "MICROSECOND",
        "HOUR",
        "DAY",
        "MINUTE",
        "SECOND",
        "WEEK",
        "MONTH",
        "QUARTER",
        "YEAR",
        "+",
    ];
    let mut parts = Vec::new();
    for tok in raw.split_whitespace() {
        let upper = tok.to_ascii_uppercase();
        if units.contains(&upper.as_str()) {
            parts.push(upper);
        } else if !tok.is_empty()
            && tok.chars().all(|c| c.is_ascii_digit() || c == '.')
            && tok.chars().any(|c| c.is_ascii_digit())
        {
            parts.push(tok.to_string());
        } else if tok.len() >= 2
            && let Some(quote) = tok.chars().next()
            && (quote == '\'' || quote == '"')
            && tok.ends_with(quote)
        {
            let inner = &tok[1..tok.len() - quote.len_utf8()];
            parts.push(format!("_utf8mb4'{inner}'"));
        } else {
            let bare = tok.trim_matches('`');
            parts.push(format!("`{bare}`"));
        }
    }
    parts.join(" ")
}

fn extract_create_table_partitions(sql: &str) -> Result<(String, Vec<Option<PartitionOption>>)> {
    let bytes = sql.as_bytes();
    let mut out = String::new();
    let mut opts = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "CREATE") {
            let mut after_create = skip_ws(bytes, i + "CREATE".len());
            // `CREATE [GLOBAL] TEMPORARY TABLE` — strip PARTITION BY the same way.
            if keyword_at(bytes, after_create, "GLOBAL") {
                after_create = skip_ws(bytes, after_create + "GLOBAL".len());
            }
            if keyword_at(bytes, after_create, "TEMPORARY") {
                after_create = skip_ws(bytes, after_create + "TEMPORARY".len());
            }
            if keyword_at(bytes, after_create, "TABLE") {
                let after_table = skip_ws(bytes, after_create + "TABLE".len());
                let after_name = skip_create_table_name(bytes, after_table);
                let after_name = skip_ws(bytes, after_name);
                if after_name < bytes.len()
                    && bytes[after_name] == b'('
                    && let Some(close) = matching_paren(bytes, after_name)
                {
                    let after_cols = skip_ws(bytes, close + 1);
                    // Table options (ENGINE/CHARSET/…) may precede PARTITION BY,
                    // including after expanding `/*!50100 PARTITION … */`.
                    let part_at = find_partition_by_after_create_cols(bytes, after_cols);
                    if let Some(part_kw) = part_at {
                        let after_part = skip_ws(bytes, part_kw + "PARTITION".len());
                        if keyword_at(bytes, after_part, "BY") {
                            let start = after_part + "BY".len();
                            let (opt, end) = parse_partition_by(bytes, skip_ws(bytes, start))?;
                            out.push_str(&sql[i..part_kw]);
                            opts.push(Some(opt));
                            i = end;
                            continue;
                        }
                    }
                    out.push_str(&sql[i..close + 1]);
                    opts.push(None);
                    i = close + 1;
                    continue;
                }
            }
        }
        out.push(sql[i..].chars().next().unwrap());
        i += sql[i..].chars().next().unwrap().len_utf8();
    }
    Ok((out, opts))
}

/// Byte index of `PARTITION` for `PARTITION BY` after CREATE TABLE column list,
/// skipping intervening table options. `None` if not found before `;` / EOF.
fn find_partition_by_after_create_cols(bytes: &[u8], mut i: usize) -> Option<usize> {
    while i < bytes.len() {
        i = skip_ws(bytes, i);
        if i >= bytes.len() || bytes[i] == b';' {
            return None;
        }
        if keyword_at(bytes, i, "PARTITION") {
            let after = skip_ws(bytes, i + "PARTITION".len());
            if keyword_at(bytes, after, "BY") {
                return Some(i);
            }
        }
        // Skip one table-option token / parenthesized value.
        if bytes[i] == b'(' {
            i = matching_paren(bytes, i)?.saturating_add(1);
            continue;
        }
        if bytes[i] == b'=' {
            i += 1;
            continue;
        }
        if bytes[i] == b'`' || bytes[i] == b'\'' || bytes[i] == b'"' {
            i = skip_ident_or_quoted(bytes, i);
            continue;
        }
        if is_ident_byte(bytes[i]) {
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    None
}

fn skip_create_table_name(bytes: &[u8], mut i: usize) -> usize {
    i = skip_ws(bytes, i);
    if keyword_at(bytes, i, "IF") {
        let after_if = skip_ws(bytes, i + 2);
        if keyword_at(bytes, after_if, "NOT") {
            let after_not = skip_ws(bytes, after_if + 3);
            if keyword_at(bytes, after_not, "EXISTS") {
                i = skip_ws(bytes, after_not + "EXISTS".len());
            }
        }
    }
    i = skip_ident_or_quoted(bytes, i);
    i = skip_ws(bytes, i);
    if i < bytes.len() && bytes[i] == b'.' {
        i = skip_ident_or_quoted(bytes, skip_ws(bytes, i + 1));
    }
    i
}

fn skip_ident_or_quoted(bytes: &[u8], mut i: usize) -> usize {
    if i >= bytes.len() {
        return i;
    }
    match bytes[i] {
        b'`' | b'"' | b'\'' => {
            let q = bytes[i];
            i += 1;
            while i < bytes.len() && bytes[i] != q {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            i
        }
        _ => {
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
            i
        }
    }
}

fn matching_paren(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' => {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() {
                    // MySQL string escapes: a backslash consumes the next
                    // character, and a doubled quote stays inside the string.
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == q {
                        if i + 1 < bytes.len() && bytes[i + 1] == q {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
            }
            b'`' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'`' {
                    i += 1;
                }
            }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// MySQL/TiDB `CAST(x AS CHAR CHARSET cs)` / `CAST(x AS CHAR CHARACTER SET cs)`:
/// sqlparser's CAST grammar stops after the type, so encode the clause as the
/// `internal::CAST_CHARSET` marker (lowered back into a CAST).
fn rewrite_mysql_cast_charset(sql: &str) -> String {
    let lower = sql.to_ascii_lowercase();
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut cursor = 0;
    let mut search = 0;
    while let Some(pos) = find_word(&lower, "cast", search) {
        let open = skip_ws(bytes, pos + "cast".len());
        if open >= bytes.len() || bytes[open] != b'(' {
            search = pos + "cast".len();
            continue;
        }
        let Some(close) = matching_paren(bytes, open) else {
            break;
        };
        let Some((value, charset)) = split_cast_charset(&sql[open + 1..close]) else {
            search = close + 1;
            continue;
        };
        out.push_str(&sql[cursor..pos]);
        out.push_str(internal::CAST_CHARSET);
        out.push('(');
        out.push_str(&value);
        out.push_str(", '");
        out.push_str(&charset);
        out.push_str("')");
        cursor = close + 1;
        search = close + 1;
    }
    out.push_str(&sql[cursor..]);
    out
}

/// `expr AS CHAR [CHARSET|CHARACTER SET] cs` → `(expr, cs)`.
fn split_cast_charset(inner: &str) -> Option<(String, String)> {
    let lower = inner.to_ascii_lowercase();
    let bytes = inner.as_bytes();
    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    let mut depth = 0i32;
    let mut as_positions: Vec<usize> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' | b'`' => {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
            }
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ if depth == 0
                && lower[i..].starts_with("as")
                && (i == 0 || !ident(bytes[i - 1]))
                && bytes.get(i + 2).is_none_or(|b| !ident(*b)) =>
            {
                as_positions.push(i)
            }
            _ => {}
        }
        i += 1;
    }
    let (pos, tail) = as_positions.into_iter().rev().find_map(|pos| {
        let tail = inner[pos + 2..].trim_start();
        tail.to_ascii_lowercase()
            .starts_with("char")
            .then_some((pos, tail))
    })?;
    let tail_lower = tail.to_ascii_lowercase();
    // `CHARACTER SET <cs>`: the offset just past the keyword pair.
    let character_set_end = || {
        let k = find_word(&tail_lower, "character", 0)?;
        let after = &tail_lower[k + "character".len()..];
        let trimmed = after.trim_start();
        trimmed.starts_with("set").then_some(())?;
        Some((
            k,
            k + "character".len() + (after.len() - trimmed.len()) + "set".len(),
        ))
    };
    let (type_part, rest) = if let Some(k) = find_word(&tail_lower, "charset", 0) {
        (&tail[..k], &tail[k + "charset".len()..])
    } else if let Some((k, consumed)) = character_set_end() {
        (&tail[..k], &tail[consumed..])
    } else {
        return None;
    };
    if !type_part.trim().to_ascii_lowercase().starts_with("char") {
        return None;
    }
    let charset = rest.trim().trim_start_matches('`').trim_end_matches('`');
    // Multi-valued index form `CHAR(..) CHARSET gbk ARRAY` keeps the trailing
    // ARRAY keyword so DDL can report the dedicated unsupported error.
    let (charset, array_suffix) = match charset
        .strip_suffix(" array")
        .or_else(|| charset.strip_suffix(" ARRAY"))
    {
        Some(base) => (base.trim(), " array"),
        None => (charset, ""),
    };
    if charset.is_empty()
        || !charset
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    Some((inner[..pos].to_string(), format!("{charset}{array_suffix}")))
}

/// TiDB allows expressions in a `FOREIGN KEY` column list (`FOREIGN KEY fk
/// ((cast(doc->'$[*]' as signed array)))`). sqlparser's grammar only accepts
/// identifiers there; replace each non-identifier item with the hidden column
/// name TiDB generates (`_V$_<constraint>_<pos>`) so DDL reports the same
/// missing-column error.
fn rewrite_foreign_key_expression_columns(sql: &str) -> String {
    let lower = sql.to_ascii_lowercase();
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut cursor = 0usize;
    let mut search = 0usize;
    while let Some(pos) = find_word(&lower, "foreign", search) {
        let key_pos = skip_ws(bytes, pos + "foreign".len());
        if !keyword_at(bytes, key_pos, "key") {
            search = pos + "foreign".len();
            continue;
        }
        let i = skip_ws(bytes, key_pos + "key".len());
        // Optional index/constraint name.
        let (fk_name, open) = if i < bytes.len() && bytes[i] != b'(' {
            let end = skip_ident_or_quoted(bytes, i);
            let name = sql[i..end]
                .trim()
                .trim_matches('`')
                .trim_matches('"')
                .to_string();
            (name, skip_ws(bytes, end))
        } else {
            (format!("fk_{}", search), i)
        };
        if open >= bytes.len() || bytes[open] != b'(' {
            search = pos + "foreign".len();
            continue;
        }
        let Some(close) = matching_paren(bytes, open) else {
            break;
        };
        let inner = &sql[open + 1..close];
        // Split on top-level commas.
        let ib = inner.as_bytes();
        let mut items = Vec::new();
        let mut depth = 0i32;
        let mut start = 0usize;
        let mut j = 0usize;
        while j < ib.len() {
            match ib[j] {
                b'\'' | b'"' | b'`' => {
                    let q = ib[j];
                    j += 1;
                    while j < ib.len() && ib[j] != q {
                        if ib[j] == b'\\' && q != b'`' {
                            j += 1;
                        }
                        j += 1;
                    }
                }
                b'(' => depth += 1,
                b')' => depth -= 1,
                b',' if depth == 0 => {
                    items.push(inner[start..j].trim().to_string());
                    start = j + 1;
                }
                _ => {}
            }
            j += 1;
        }
        items.push(inner[start..].trim().to_string());
        let mut changed = false;
        let mut rendered = Vec::new();
        for (part_idx, item) in items.iter().enumerate() {
            let ident = item
                .strip_prefix('`')
                .and_then(|rest| rest.strip_suffix('`'))
                .or_else(|| {
                    item.strip_prefix('"')
                        .and_then(|rest| rest.strip_suffix('"'))
                })
                .unwrap_or(item);
            let simple = !ident.is_empty()
                && ident
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$'));
            if simple {
                rendered.push(item.clone());
            } else {
                changed = true;
                rendered.push(format!("_V$_{fk_name}_{part_idx}"));
            }
        }
        if changed {
            out.push_str(&sql[cursor..open + 1]);
            out.push_str(&rendered.join(", "));
            out.push(')');
            cursor = close + 1;
        }
        search = close + 1;
    }
    out.push_str(&sql[cursor..]);
    out
}

/// MySQL `INSERT INTO t PARTITION (p0, p1) (a, b) VALUES …` — sqlparser only
/// accepts the column list *before* `PARTITION`, so swap them before parsing.
fn rewrite_insert_partition_columns(sql: &str) -> String {
    let lower = sql.to_ascii_lowercase();
    let bytes = sql.as_bytes();
    let Some(ins) = find_word(&lower, "insert", 0) else {
        return sql.to_string();
    };
    let Some(into) = find_word(&lower, "into", ins + "insert".len()) else {
        return sql.to_string();
    };
    // Table name: `t`, `db.t`, `` `db`.`t` ``.
    let mut i = skip_ws(bytes, into + "into".len());
    while i < bytes.len() {
        match bytes[i] {
            b'`' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'`' {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            }
            b'.' => i += 1,
            b if is_ident_byte(b) => i += 1,
            _ => break,
        }
    }
    i = skip_ws(bytes, i);
    if !keyword_at(bytes, i, "PARTITION") {
        return sql.to_string();
    }
    let part_open = skip_ws(bytes, i + "PARTITION".len());
    if part_open >= bytes.len() || bytes[part_open] != b'(' {
        return sql.to_string();
    }
    let Some(part_close) = matching_paren(bytes, part_open) else {
        return sql.to_string();
    };
    let col_open = skip_ws(bytes, part_close + 1);
    if col_open >= bytes.len() || bytes[col_open] != b'(' {
        return sql.to_string();
    }
    let Some(col_close) = matching_paren(bytes, col_open) else {
        return sql.to_string();
    };
    let table_end = skip_ws(bytes, into + "into".len());
    // `table_end` is where the table name starts; find where it ends again.
    let mut table_stop = table_end;
    while table_stop < bytes.len() {
        match bytes[table_stop] {
            b'`' => {
                table_stop += 1;
                while table_stop < bytes.len() && bytes[table_stop] != b'`' {
                    table_stop += 1;
                }
                if table_stop < bytes.len() {
                    table_stop += 1;
                }
            }
            b'.' => table_stop += 1,
            b if is_ident_byte(b) => table_stop += 1,
            _ => break,
        }
    }
    format!(
        "{} {} PARTITION ({}){}",
        &sql[..table_stop],
        &sql[col_open..=col_close],
        &sql[part_open + 1..part_close],
        &sql[col_close + 1..]
    )
}

/// First `word` occurrence at a word boundary at or after `from`.
fn find_word(haystack: &str, word: &str, from: usize) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let mut i = from;
    while let Some(pos) = haystack[i..].find(word) {
        let start = i + pos;
        let end = start + word.len();
        let before_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        let after_ok = end >= bytes.len() || !is_ident_byte(bytes[end]);
        if before_ok && after_ok {
            return Some(start);
        }
        i = end;
    }
    None
}

/// TiDB-shaped 1064 for a syntax error in the original statement bytes.
///
/// `near_start` is where the `near "…"` snippet begins (usually right after the
/// offending token); `col_index` is the 0-based byte the error column points at
/// (TiDB reports the token's last byte for keyword token failures).
fn syntax_error_at(sql: &[u8], near_start: usize, col_index: usize) -> Error {
    let len = sql.len();
    let near_start = near_start.min(len);
    let col_index = col_index.min(len);
    let near = String::from_utf8_lossy(&sql[near_start..]);
    let near = near.trim_end();
    let line = sql[..col_index].iter().filter(|b| **b == b'\n').count() + 1;
    // TiDB's lexer counts the newline byte itself as column 1 of the next
    // line, so the recorded column is one past the usual 1-based offset.
    let line_start = sql[..col_index]
        .iter()
        .rposition(|b| *b == b'\n')
        .unwrap_or(0);
    let col = col_index - line_start + 1;
    Error::new(
        ERR_PARSE_ERROR,
        format!(
            // TiDB's mysql err message keeps a trailing space after the quote.
            "You have an error in your SQL syntax; check the manual that corresponds to your TiDB version for the right syntax to use line {line} column {col} near \"{near}\" "
        ),
    )
}

/// `p0`, `P1`, … partition names in `INSERT … PARTITION (...)`.
/// One scalar LIST / LIST COLUMNS literal: `NULL`, number, or quoted string.
fn parse_list_literal(v: &str, sql: &[u8], v_abs: usize) -> Result<ListLiteral> {
    let v = v.trim();
    if v.eq_ignore_ascii_case("null") {
        return Ok(ListLiteral::Null);
    }
    if v.eq_ignore_ascii_case("default") {
        // Bare DEFAULT is only valid as a top-level VALUES IN entry, not inside
        // a tuple — callers must reject that before reaching here.
        let end = v_abs + v.len();
        return Err(syntax_error_at(sql, end, end));
    }
    let bytes = v.as_bytes();
    // Hex / `0x…` / `x'…'` LIST values: keep the raw bytes as `_binary 0x…`
    // (TiDB `generatePartValuesWithTp`). Decoding via UTF-8 lossy would mangle
    // varbinary keys such as `x'ffacadeb…'` and then fail the flen 1654 check.
    if let Some(raw) = decode_list_hex_literal(v) {
        return Ok(ListLiteral::String(format_binary_hex_bound(&raw)));
    }
    if let Some(canonical) = canonical_string_bound(v) {
        // `canonical_string_bound` returns the escaped `'…'` text; store the
        // raw value so comparisons and re-escaping work on real characters.
        let inner = &canonical[1..canonical.len() - 1];
        return Ok(ListLiteral::String(unescape_mysql_literal(inner, b'\'')));
    }
    // Numeric (optional leading sign). Keep text so unsigned bigint survives.
    let num = if bytes.first().is_some_and(|b| *b == b'+' || *b == b'-') {
        &v[1..]
    } else {
        v
    };
    if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(ListLiteral::Number(v.to_string()));
    }
    // A constant function expression (`to_seconds('…')`) is evaluated when the
    // partition definition is built.
    if let Some(head) = v.split('(').next()
        && v.contains('(')
        && !head.trim().is_empty()
        && head
            .trim()
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
    {
        return Ok(ListLiteral::Expr(v.to_string()));
    }
    // A bare keyword (`MAXVALUE`) is lexed as a token: TiDB's `near` snippet
    // starts at the token while the column points at its last byte.
    let end = v_abs + v.len();
    Err(syntax_error_at(sql, v_abs, end.saturating_sub(1)))
}

/// Byte ranges of a `VALUES IN (…)` body split on top-level commas
/// (respecting quotes/parens). Chunks are not trimmed.
fn split_list_item_ranges(body: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut in_quote: Option<u8> = None;
    let mut start = 0usize;
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            // Backslash escape (`\'`, `\\`) keeps the next byte inside the
            // literal; without this a `\'` would close the quote early and a
            // comma-separated `VALUES IN` body would not split.
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                // SQL escaping: doubled quote stays inside the literal.
                if i + 1 < bytes.len() && bytes[i + 1] == q {
                    i += 2;
                    continue;
                }
                in_quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' => in_quote = Some(b),
            b'(' => depth += 1,
            b')' => depth -= 1,
            b',' if depth == 0 => {
                if !body[start..i].trim().is_empty() {
                    out.push((start, i));
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if !body[start..].trim().is_empty() {
        out.push((start, body.len()));
    }
    out
}

/// Parse one `VALUES IN` entry: `DEFAULT`, a parenthesized tuple, or a scalar.
fn parse_list_in_entry(item: &str, sql: &[u8], item_abs: usize) -> Result<ListInEntry> {
    let item = item.trim();
    if item.eq_ignore_ascii_case("default") {
        return Ok(ListInEntry::Default);
    }
    let bytes = item.as_bytes();
    if bytes.first() == Some(&b'(') {
        let close =
            matching_paren(bytes, 0).ok_or_else(|| Error::unsupported("unclosed LIST tuple"))?;
        if close + 1 != bytes.len() {
            let at = item_abs + close;
            return Err(syntax_error_at(sql, at, at));
        }
        let inner = &item[1..close];
        // `(default)` alone is invalid (DEFAULT cannot be wrapped).
        if inner.trim().eq_ignore_ascii_case("default") {
            let lead = inner.len() - inner.trim_start().len();
            let end = item_abs + 1 + lead + inner.trim().len();
            return Err(syntax_error_at(sql, end, end));
        }
        let mut row = Vec::new();
        for (s, e) in split_list_item_ranges(inner) {
            let part = inner[s..e].trim();
            if part.eq_ignore_ascii_case("default") {
                let lead = inner[s..e].len() - inner[s..e].trim_start().len();
                let end = item_abs + 1 + s + lead + part.len();
                return Err(syntax_error_at(sql, end, end));
            }
            let lead = inner[s..e].len() - inner[s..e].trim_start().len();
            row.push(parse_list_literal(part, sql, item_abs + 1 + s + lead)?);
        }
        if row.is_empty() {
            return Err(Error::unsupported("empty LIST tuple"));
        }
        return Ok(ListInEntry::Row(row));
    }
    Ok(ListInEntry::Row(vec![parse_list_literal(
        item, sql, item_abs,
    )?]))
}

fn parse_list_in_values(body: &str, sql: &[u8], body_abs: usize) -> Result<Vec<ListInEntry>> {
    let mut entries = Vec::new();
    for (s, e) in split_list_item_ranges(body) {
        let raw = &body[s..e];
        let item = raw.trim();
        let lead = raw.len() - raw.trim_start().len();
        entries.push(parse_list_in_entry(item, sql, body_abs + s + lead)?);
    }
    if entries.is_empty() {
        // Empty `VALUES IN ()`: the error points at the closing paren.
        let at = body_abs + body.len();
        return Err(syntax_error_at(sql, at, at));
    }
    Ok(entries)
}

fn insert_partition_names(exprs: Option<&Vec<Expr>>) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for e in exprs.map(Vec::as_slice).unwrap_or(&[]) {
        match e {
            Expr::Identifier(id) => out.push(id.value.clone()),
            Expr::CompoundIdentifier(parts) if parts.len() == 1 => {
                out.push(parts[0].value.clone());
            }
            other => return Err(Error::unsupported(format!("INSERT PARTITION {other}"))),
        }
    }
    Ok(out)
}

/// TiDB `UPDATE INDEXES (idx GLOBAL, idx2 LOCAL, …)` after `PARTITION BY …`.
/// Returns the entries and the position right after the clause (or `from`
/// when the clause is absent).
fn parse_update_indexes(bytes: &[u8], from: usize) -> Result<(Vec<IndexUpdate>, usize)> {
    if !keyword_at(bytes, from, "UPDATE") {
        return Ok((Vec::new(), from));
    }
    let mut i = skip_ws(bytes, from + "UPDATE".len());
    if !keyword_at(bytes, i, "INDEXES") {
        return Err(Error::unsupported("UPDATE"));
    }
    i = skip_ws(bytes, i + "INDEXES".len());
    if i >= bytes.len() || bytes[i] != b'(' {
        return Err(Error::new(
            ERR_PARSE_ERROR,
            "You have an error in your SQL syntax; expected '(' after UPDATE INDEXES",
        ));
    }
    let close = matching_paren(bytes, i).ok_or_else(|| {
        Error::new(
            ERR_PARSE_ERROR,
            "You have an error in your SQL syntax; unbalanced UPDATE INDEXES list",
        )
    })?;
    let body = std::str::from_utf8(&bytes[i + 1..close])
        .map_err(|_| Error::new(ERR_PARSE_ERROR, "invalid UPDATE INDEXES list"))?;
    let mut updates = Vec::new();
    for item in split_top_level_items(body) {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let tokens = split_ident_words(item);
        let (name, option) = match tokens.last() {
            Some(last) if last.eq_ignore_ascii_case("global") => {
                (tokens[..tokens.len() - 1].join(" "), true)
            }
            Some(last) if last.eq_ignore_ascii_case("local") => {
                (tokens[..tokens.len() - 1].join(" "), false)
            }
            _ => {
                return Err(Error::new(
                    ERR_PARSE_ERROR,
                    "You have an error in your SQL syntax; UPDATE INDEXES needs GLOBAL or LOCAL",
                ));
            }
        };
        updates.push(IndexUpdate {
            name,
            global: option,
        });
    }
    Ok((updates, skip_ws(bytes, close + 1)))
}

/// Split a comma separated clause body at top level (no nested parens here).
fn split_top_level_items(body: &str) -> Vec<&str> {
    body.split(',').collect()
}

/// Split an index-name + option fragment into its whitespace separated words,
/// stripping surrounding backticks/quotes.
fn split_ident_words(item: &str) -> Vec<String> {
    item.split_whitespace()
        .map(|word| word.trim_matches('`').trim_matches('"').to_string())
        .collect()
}

fn parse_partition_by(bytes: &[u8], mut i: usize) -> Result<(PartitionOption, usize)> {
    // SUBPARTITION BY is accepted under RANGE/LIST (TiDB strips it) and
    // rejected under HASH/KEY with ErrSubpartition.
    // `LINEAR KEY/HASH` parses but builds the ordinary (non-linear) form; DDL
    // reports TiDB's 8200 warning after the table is built.
    let linear = keyword_at(bytes, i, "LINEAR");
    if linear {
        i = skip_ws(bytes, i + "LINEAR".len());
    }
    let tp = if keyword_at(bytes, i, "RANGE") {
        i = skip_ws(bytes, i + "RANGE".len());
        PartitionType::Range
    } else if keyword_at(bytes, i, "HASH") {
        i = skip_ws(bytes, i + "HASH".len());
        PartitionType::Hash
    } else if keyword_at(bytes, i, "LIST") {
        i = skip_ws(bytes, i + "LIST".len());
        PartitionType::List
    } else if keyword_at(bytes, i, "KEY") {
        i = skip_ws(bytes, i + "KEY".len());
        PartitionType::Key
    } else {
        return Err(Error::unsupported("partition type"));
    };
    let range_columns =
        matches!(tp, PartitionType::Range | PartitionType::List) && keyword_at(bytes, i, "COLUMNS");
    if range_columns {
        i = skip_ws(bytes, i + "COLUMNS".len());
    }
    // `KEY ALGORITHM = 1|2` is accepted (the value only steers the legacy
    // key-hash function); any other value is a syntax error like TiDB's
    // `PartitionKeyAlgorithmOpt`.
    if matches!(tp, PartitionType::Key) && keyword_at(bytes, i, "ALGORITHM") {
        i = skip_ws(bytes, i + "ALGORITHM".len());
        if i < bytes.len() && bytes[i] == b'=' {
            i = skip_ws(bytes, i + 1);
        }
        let (algorithm, end) = parse_u64_at(bytes, i)?;
        if algorithm != 1 && algorithm != 2 {
            return Err(Error::new(
                sealdb_errno::ERR_SYNTAX,
                "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use",
            ));
        }
        i = skip_ws(bytes, end);
    }
    if i >= bytes.len() || bytes[i] != b'(' {
        return Err(Error::unsupported("PARTITION BY expression"));
    }
    let close = matching_paren(bytes, i).ok_or_else(|| Error::unsupported("PARTITION BY"))?;
    let inner = std::str::from_utf8(&bytes[i + 1..close])
        .map_err(|_| Error::new(ERR_PARSE_ERROR, "invalid partition column"))?;
    let key_partition = matches!(tp, PartitionType::Key);
    let (column, columns, expr) = parse_partition_key(inner, range_columns, key_partition)?;
    i = skip_ws(bytes, close + 1);
    match tp {
        PartitionType::Hash | PartitionType::Key => {
            // TiDB defaults to 1 partition when `PARTITIONS n` is omitted.
            let (num, end) = if keyword_at(bytes, i, "PARTITIONS") {
                i = skip_ws(bytes, i + "PARTITIONS".len());
                let (num, end) = parse_u64_at(bytes, i)?;
                if num == 0 {
                    return Err(Error::unsupported("HASH/KEY PARTITIONS 0"));
                }
                (Some(num), end)
            } else {
                (None, i)
            };
            let (has_sub, end) = parse_optional_subpartition(bytes, skip_ws(bytes, end))?;
            if has_sub {
                return Err(subpartition_mix_error());
            }
            // `PARTITION BY KEY (...)(PARTITION p0, PARTITION p1, …)` names the
            // partitions; with no list TiDB generates `p0..p(n-1)`.
            let (defs, end) = if end < bytes.len() && bytes[end] == b'(' {
                let close = matching_paren(bytes, end)
                    .ok_or_else(|| Error::unsupported("HASH/KEY partition list"))?;
                let body = std::str::from_utf8(&bytes[end + 1..close])
                    .map_err(|_| Error::new(ERR_PARSE_ERROR, "invalid HASH/KEY partitions"))?;
                (parse_hash_key_defs(body)?, close + 1)
            } else {
                (Vec::new(), end)
            };
            let num = if defs.is_empty() {
                num.unwrap_or(1)
            } else {
                if let Some(num) = num
                    && num != defs.len() as u64
                {
                    return Err(Error::new(1484, "Wrong number of partitions defined"));
                }
                defs.len() as u64
            };
            Ok((
                PartitionOption {
                    tp,
                    column,
                    columns,
                    expr,
                    defs,
                    num,
                    subpartition_ignored: false,
                    linear,
                    range_columns,
                    interval_expr: None,
                    interval_first: None,
                    interval_last: None,
                    interval_null: false,
                    interval_maxvalue: false,
                    interval_error: None,
                },
                end,
            ))
        }
        PartitionType::Range => {
            // TiDB RANGE INTERVAL (…) FIRST … LAST … [NULL] [MAXVALUE].
            // `rewrite_interval_function` may already have renamed the
            // `INTERVAL (` prefix to the placeholder function name.
            if keyword_at(bytes, i, "INTERVAL") || keyword_at(bytes, i, internal::INTERVAL_FN) {
                let (opt, end) =
                    parse_range_interval(bytes, i, tp, column, columns, expr, range_columns)?;
                return Ok((opt, end));
            }
            let (has_sub, next) = parse_optional_subpartition(bytes, i)?;
            i = next;
            if i >= bytes.len() || bytes[i] != b'(' {
                return Err(Error::unsupported("RANGE without partitions"));
            }
            let end = matching_paren(bytes, i)
                .ok_or_else(|| Error::unsupported("RANGE partition list"))?;
            let body = std::str::from_utf8(&bytes[i + 1..end])
                .map_err(|_| Error::new(ERR_PARSE_ERROR, "invalid RANGE partitions"))?;
            let defs = parse_range_defs(body, bytes, i + 1)?;
            Ok((
                PartitionOption {
                    tp,
                    column,
                    columns,
                    expr,
                    num: defs.len() as u64,
                    defs,
                    subpartition_ignored: has_sub,
                    linear: false,
                    range_columns,
                    interval_expr: None,
                    interval_first: None,
                    interval_last: None,
                    interval_null: false,
                    interval_maxvalue: false,
                    interval_error: None,
                },
                end + 1,
            ))
        }
        PartitionType::List => {
            let (has_sub, next) = parse_optional_subpartition(bytes, i)?;
            i = next;
            if i >= bytes.len() || bytes[i] != b'(' {
                return Err(Error::unsupported("LIST without partitions"));
            }
            let end = matching_paren(bytes, i)
                .ok_or_else(|| Error::unsupported("LIST partition list"))?;
            let body = std::str::from_utf8(&bytes[i + 1..end])
                .map_err(|_| Error::new(ERR_PARSE_ERROR, "invalid LIST partitions"))?;
            let defs = parse_list_defs(body, bytes, i + 1)?;
            Ok((
                PartitionOption {
                    tp,
                    column,
                    columns,
                    expr,
                    num: defs.len() as u64,
                    defs,
                    subpartition_ignored: has_sub,
                    linear: false,
                    range_columns,
                    interval_expr: None,
                    interval_first: None,
                    interval_last: None,
                    interval_null: false,
                    interval_maxvalue: false,
                    interval_error: None,
                },
                end + 1,
            ))
        }
    }
}

/// `INTERVAL (expr) FIRST PARTITION LESS THAN (x) LAST PARTITION LESS THAN (y)
/// [NULL PARTITION] [MAXVALUE PARTITION]`.
fn parse_interval_alter(bytes: &[u8], start: usize) -> Result<Option<(AlterPartOp, usize)>> {
    let mut i = skip_ws(bytes, start);
    if keyword_at(bytes, i, "MERGE") {
        i = skip_ws(bytes, i + "MERGE".len());
        if !keyword_at(bytes, i, "FIRST") {
            return Ok(None);
        }
        i = skip_ws(bytes, i + "FIRST".len());
        if !keyword_at(bytes, i, "PARTITION") {
            return Ok(None);
        }
        i = skip_ws(bytes, i + "PARTITION".len());
        let (bound, next) = parse_alter_less_than(bytes, i)?;
        return Ok(Some((AlterPartOp::MergeFirstPartition(bound), next)));
    }
    if keyword_at(bytes, i, "SPLIT") {
        i = skip_ws(bytes, i + "SPLIT".len());
        if !(keyword_at(bytes, i, "MAXVALUE") || keyword_at(bytes, i, "LAST")) {
            return Ok(None);
        }
        let kw = if keyword_at(bytes, i, "MAXVALUE") {
            "MAXVALUE"
        } else {
            "LAST"
        };
        i = skip_ws(bytes, i + kw.len());
        if !keyword_at(bytes, i, "PARTITION") {
            return Ok(None);
        }
        i = skip_ws(bytes, i + "PARTITION".len());
        let (bound, next) = parse_alter_less_than(bytes, i)?;
        return Ok(Some((AlterPartOp::SplitMaxvaluePartition(bound), next)));
    }
    if keyword_at(bytes, i, "FIRST") {
        i = skip_ws(bytes, i + "FIRST".len());
        if !keyword_at(bytes, i, "PARTITION") {
            return Ok(None);
        }
        i = skip_ws(bytes, i + "PARTITION".len());
        let (bound, next) = parse_alter_less_than(bytes, i)?;
        return Ok(Some((AlterPartOp::FirstPartition(bound), next)));
    }
    if keyword_at(bytes, i, "LAST") {
        i = skip_ws(bytes, i + "LAST".len());
        if !keyword_at(bytes, i, "PARTITION") {
            return Ok(None);
        }
        i = skip_ws(bytes, i + "PARTITION".len());
        let (bound, next) = parse_alter_less_than(bytes, i)?;
        return Ok(Some((AlterPartOp::LastPartition(bound), next)));
    }
    Ok(None)
}

fn parse_alter_less_than(bytes: &[u8], mut i: usize) -> Result<(String, usize)> {
    i = skip_ws(bytes, i);
    if !keyword_at(bytes, i, "LESS") {
        return Err(Error::unsupported("PARTITION LESS THAN"));
    }
    i = skip_ws(bytes, i + "LESS".len());
    if !keyword_at(bytes, i, "THAN") {
        return Err(Error::unsupported("PARTITION LESS THAN"));
    }
    i = skip_ws(bytes, i + "THAN".len());
    read_interval_bound(bytes, i)
}

fn parse_range_interval(
    bytes: &[u8],
    mut i: usize,
    tp: PartitionType,
    column: String,
    columns: Vec<String>,
    expr: Option<String>,
    range_columns: bool,
) -> Result<(PartitionOption, usize)> {
    let interval_kw = if keyword_at(bytes, i, "INTERVAL") {
        "INTERVAL"
    } else {
        internal::INTERVAL_FN
    };
    i = skip_ws(bytes, i + interval_kw.len());
    if i >= bytes.len() || bytes[i] != b'(' {
        return Err(Error::unsupported("INTERVAL (expr)"));
    }
    let close = matching_paren(bytes, i).ok_or_else(|| Error::unsupported("INTERVAL"))?;
    let interval_expr = std::str::from_utf8(&bytes[i + 1..close])
        .unwrap_or_default()
        .trim()
        .to_string();
    i = skip_ws(bytes, close + 1);
    if !keyword_at(bytes, i, "FIRST") {
        return Err(Error::unsupported("INTERVAL FIRST PARTITION"));
    }
    i = skip_ws(bytes, i + "FIRST".len());
    if !keyword_at(bytes, i, "PARTITION") {
        return Err(Error::unsupported("INTERVAL FIRST PARTITION"));
    }
    i = skip_ws(bytes, i + "PARTITION".len());
    if !keyword_at(bytes, i, "LESS") {
        return Err(Error::unsupported("INTERVAL FIRST LESS THAN"));
    }
    i = skip_ws(bytes, i + "LESS".len());
    if !keyword_at(bytes, i, "THAN") {
        return Err(Error::unsupported("INTERVAL FIRST LESS THAN"));
    }
    i = skip_ws(bytes, i + "THAN".len());
    let (first, next) = read_interval_bound(bytes, i)?;
    i = skip_ws(bytes, next);
    if !keyword_at(bytes, i, "LAST") {
        return Err(Error::unsupported("INTERVAL LAST PARTITION"));
    }
    i = skip_ws(bytes, i + "LAST".len());
    if !keyword_at(bytes, i, "PARTITION") {
        return Err(Error::unsupported("INTERVAL LAST PARTITION"));
    }
    i = skip_ws(bytes, i + "PARTITION".len());
    if !keyword_at(bytes, i, "LESS") {
        return Err(Error::unsupported("INTERVAL LAST LESS THAN"));
    }
    i = skip_ws(bytes, i + "LESS".len());
    if !keyword_at(bytes, i, "THAN") {
        return Err(Error::unsupported("INTERVAL LAST LESS THAN"));
    }
    i = skip_ws(bytes, i + "THAN".len());
    let (last, next) = read_interval_bound(bytes, i)?;
    i = skip_ws(bytes, next);
    let mut interval_null = false;
    let mut interval_maxvalue = false;
    if keyword_at(bytes, i, "NULL") {
        i = skip_ws(bytes, i + "NULL".len());
        if keyword_at(bytes, i, "PARTITION") {
            interval_null = true;
            i = skip_ws(bytes, i + "PARTITION".len());
        }
    }
    if keyword_at(bytes, i, "MAXVALUE") {
        i = skip_ws(bytes, i + "MAXVALUE".len());
        if keyword_at(bytes, i, "PARTITION") {
            interval_maxvalue = true;
            i = skip_ws(bytes, i + "PARTITION".len());
        }
    }
    // Expand when possible; TIMESTAMP/illegal types are rejected later in DDL
    // (1659) so parse must not fail first with a generic 8200.
    let (defs, interval_error) = match expand_interval_defs(
        &interval_expr,
        &first,
        &last,
        interval_null,
        interval_maxvalue,
    ) {
        Ok(defs) => (defs, None),
        Err(err) if err.code == 8200 => {
            // Keep INTERVAL metadata; DDL decides 1659 vs 8200 from column types
            // and re-reports this exact 8200 message when the types are legal.
            (Vec::new(), Some(err.message.clone()))
        }
        Err(err) => return Err(err),
    };
    Ok((
        PartitionOption {
            tp,
            column,
            columns,
            expr,
            num: defs.len() as u64,
            defs,
            subpartition_ignored: false,
            linear: false,
            range_columns,
            interval_expr: Some(interval_expr),
            interval_first: Some(first),
            interval_last: Some(last),
            interval_null,
            interval_maxvalue,
            interval_error,
        },
        i,
    ))
}

fn read_interval_bound(bytes: &[u8], i: usize) -> Result<(String, usize)> {
    if i < bytes.len() && bytes[i] == b'(' {
        let close = matching_paren(bytes, i).ok_or_else(|| Error::unsupported("LESS THAN"))?;
        let inner = std::str::from_utf8(&bytes[i + 1..close])
            .unwrap_or_default()
            .trim()
            .to_string();
        return Ok((inner, close + 1));
    }
    Err(Error::unsupported("LESS THAN (bound)"))
}

/// Expand TiDB RANGE INTERVAL into concrete PARTITION defs.
pub fn expand_interval_defs(
    interval: &str,
    first: &str,
    last: &str,
    null_part: bool,
    maxvalue: bool,
) -> Result<Vec<PartitionDef>> {
    let first = first.trim();
    let last = last.trim();
    // NULL / empty FIRST or LAST cannot generate a partition list.
    if is_interval_null_bound(first) {
        return Err(Error::new(
            8200,
            "Unsupported INTERVAL partitioning: Error when generating partition values",
        ));
    }
    if is_interval_null_bound(last) {
        // TiDB surfaces a FIRST+n*INTERVAL mismatch with an empty expr.
        let step_txt = parse_interval_step(interval)
            .map(|s| s.to_string())
            .unwrap_or_else(|_| interval.trim().to_string());
        return Err(Error::new(
            8200,
            format!(
                "Unsupported INTERVAL: expr () not matching FIRST + n INTERVALs ({first} + n * {step_txt})"
            ),
        ));
    }
    // Quoted / NULL / non-numeric INTERVAL values → "should be a positive number".
    if interval_step_must_be_positive_number(interval) {
        return Err(Error::new(
            8200,
            "Unsupported INTERVAL, should be a positive number",
        ));
    }
    let mut defs = Vec::new();
    if null_part {
        // Placeholder; DDL rewrites to the column type minimum (unsigned → 0).
        defs.push({
            let mut d = PartitionDef::named("P_NULL");
            d.less_than = Some(i64::MIN.to_string());
            d
        });
    }
    // Quoted FIRST/LAST bounds are date/datetime/string, never INT. Treating
    // `'0'`/`'10000000'` as integers would invent partitions and surface 1654
    // instead of TiDB's 8200 for VARCHAR RANGE COLUMNS + INTERVAL.
    let quoted_bounds = first.starts_with('\'') || last.starts_with('\'');
    if !quoted_bounds {
        if let (Ok(step), Ok(mut cur), Ok(end)) = (
            parse_interval_step(interval),
            first.parse::<i64>(),
            last.parse::<i64>(),
        ) {
            if step <= 0 {
                return Err(Error::new(
                    8200,
                    "Unsupported INTERVAL, should be a positive number",
                ));
            }
            // LAST must land on FIRST + n * INTERVAL (TiDB).
            if end < cur || (end - cur) % step != 0 {
                return Err(Error::new(
                    8200,
                    format!(
                        "Unsupported INTERVAL: expr ({end}) not matching FIRST + n INTERVALs ({first} + n * {step})"
                    ),
                ));
            }
            while cur <= end {
                let mut d = PartitionDef::named(format!("P_LT_{cur}"));
                d.less_than = Some(cur.to_string());
                defs.push(d);
                cur = cur.saturating_add(step);
            }
        } else {
            defs.extend(expand_temporal_interval(interval, first, last)?);
        }
    } else {
        // Temporal interval: generate by repeatedly adding the unit.
        defs.extend(expand_temporal_interval(interval, first, last)?);
    }
    if maxvalue {
        let mut d = PartitionDef::named("P_MAXVALUE");
        d.less_than = None;
        d.missing_bound = false;
        defs.push(d);
    }
    if defs.is_empty() {
        return Err(Error::unsupported("INTERVAL produced no partitions"));
    }
    // TiDB `mysql.PartitionCountLimit` (8192): an INTERVAL range that would
    // produce more partitions is rejected before any DDL work (1499).
    if defs.len() > 8192 {
        return Err(Error::new(
            1499,
            "Too many partitions (including subpartitions) were defined",
        ));
    }
    Ok(defs)
}

fn is_interval_null_bound(s: &str) -> bool {
    s.is_empty() || s.eq_ignore_ascii_case("NULL")
}

fn interval_step_must_be_positive_number(interval: &str) -> bool {
    let t = interval.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("NULL") {
        return true;
    }
    if (t.starts_with('\'') && t.ends_with('\'')) || (t.starts_with('"') && t.ends_with('"')) {
        return true;
    }
    false
}

fn parse_interval_step(interval: &str) -> Result<i64> {
    let t = interval.trim();
    // `N * M * …` (suite uses `1000 * 1000`).
    if t.contains('*') {
        let mut prod: i64 = 1;
        for part in t.split('*') {
            let n: i64 = part.trim().parse().map_err(|_| {
                Error::new(8200, "Unsupported INTERVAL, should be a positive number")
            })?;
            prod = prod.saturating_mul(n);
        }
        return Ok(prod);
    }
    // Bare number, or `N UNIT` where UNIT is ignored for numeric columns.
    let num: String = t
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-' || *c == '+')
        .collect();
    // Reject `123abc` / trailing junk that is not a time unit word.
    let rest = t[num.len()..].trim();
    if !num.is_empty() && !rest.is_empty() {
        let unit_ok = rest
            .chars()
            .all(|c| c.is_ascii_alphabetic() || c.is_ascii_whitespace());
        if !unit_ok {
            return Err(Error::new(
                8200,
                "Unsupported INTERVAL, should be a positive number",
            ));
        }
    }
    num.parse::<i64>()
        .map_err(|_| Error::new(8200, "Unsupported INTERVAL, should be a positive number"))
}

fn expand_temporal_interval(interval: &str, first: &str, last: &str) -> Result<Vec<PartitionDef>> {
    // Minimal WEEK/MONTH support for the suite: advance date strings.
    let parts: Vec<&str> = interval.split_whitespace().collect();
    let (n, unit) = match parts.as_slice() {
        [n, u] => (
            n.parse::<i64>().map_err(|_| {
                Error::new(8200, "Unsupported INTERVAL, should be a positive number")
            })?,
            u.to_ascii_uppercase(),
        ),
        _ => {
            return Err(Error::new(
                8200,
                "Unsupported INTERVAL partitioning, only supports Date, Datetime and INT types",
            ));
        }
    };
    if n <= 0 {
        return Err(Error::new(
            8200,
            "Unsupported INTERVAL, should be a positive number",
        ));
    }
    let strip = |s: &str| s.trim().trim_matches('\'').to_string();
    let first = strip(first);
    let last = strip(last);
    let sub_day = matches!(
        unit.as_str(),
        "HOUR" | "HOURS" | "MINUTE" | "MINUTES" | "SECOND" | "SECONDS"
    );
    // A time-of-day bound or step means a DATETIME key: TiDB formats every
    // generated bound with the full `YYYY-MM-DD HH:MM:SS` width.
    if sub_day || first.len() > 10 || last.len() > 10 {
        return expand_datetime_interval(interval, n, &unit, &first, &last);
    }
    let mut defs = Vec::new();
    // TiDB adds `n` intervals to the ORIGINAL FIRST bound each time, so a
    // month step from the 31st keeps clamping per month (`2022-01-31` + 2
    // months is `2022-03-31`, not `2022-03-28`).
    let advance = |base: &str, count: i64| -> Result<String> {
        match unit.as_str() {
            "WEEK" | "WEEKS" => add_days_ymd(base, 7 * count),
            "DAY" | "DAYS" => add_days_ymd(base, count),
            "MONTH" | "MONTHS" => add_months_ymd(base, count),
            "YEAR" | "YEARS" => add_months_ymd(base, 12 * count),
            "QUARTER" | "QUARTERS" => add_months_ymd(base, 3 * count),
            "HOUR" | "HOURS" | "MINUTE" | "MINUTES" | "SECOND" | "SECONDS" => {
                // Datetime-with-time intervals; advance at day granularity when
                // the bound is date-only, otherwise reject for unsupported.
                if base.len() <= 10 {
                    add_days_ymd(base, count)
                } else {
                    Err(Error::new(
                        8200,
                        "Unsupported INTERVAL partitioning, only supports YEAR, QUARTER, MONTH, WEEK, DAY, HOUR, MINUTE and SECOND as time unit",
                    ))
                }
            }
            _ => Err(Error::new(
                8200,
                "Unsupported INTERVAL partitioning, only supports YEAR, QUARTER, MONTH, WEEK, DAY, HOUR, MINUTE and SECOND as time unit",
            )),
        }
    };
    let mut step_index = 0i64;
    loop {
        let cur = if step_index == 0 {
            first.clone()
        } else {
            advance(&first, step_index * n)?
        };
        if cur > last {
            return Err(Error::new(
                8200,
                format!(
                    "Unsupported INTERVAL: expr ({last}) not matching FIRST + n INTERVALs ({first} + n * {})",
                    interval.trim()
                ),
            ));
        }
        let mut d = PartitionDef::named(format!("P_LT_{cur}"));
        d.less_than = Some(format!("'{cur}'"));
        defs.push(d);
        if cur == last {
            break;
        }
        step_index += 1;
        if step_index > 10_000 {
            break;
        }
    }
    Ok(defs)
}

/// `(days since epoch, seconds of day)` of `YYYY-MM-DD[ HH:MM:SS]`.
fn parse_interval_datetime(text: &str) -> Option<(i64, i64)> {
    let (date, time) = match text.split_once(' ') {
        Some((d, t)) => (d, t.trim()),
        None => (text, ""),
    };
    let mut ymd = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, d) = (ymd.next()??, ymd.next()??, ymd.next()??);
    if ymd.next().is_some() {
        return None;
    }
    let secs = if time.is_empty() {
        0
    } else {
        let mut hms = time.split(':').map(|p| p.parse::<i64>().ok());
        let (h, mi, s) = (hms.next()??, hms.next()??, hms.next().unwrap_or(Some(0))?);
        h * 3600 + mi * 60 + s
    };
    Some((ymd_to_days(y as i32, m as u32, d as u32), secs))
}

fn format_interval_datetime(days: i64, secs: i64) -> String {
    let (y, m, d) = days_to_ymd(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// INTERVAL expansion over a DATETIME key: `FIRST + k * n UNIT` for
/// `k = 0, 1, …` until it reaches LAST exactly (TiDB 8200 otherwise).
fn expand_datetime_interval(
    interval: &str,
    n: i64,
    unit: &str,
    first: &str,
    last: &str,
) -> Result<Vec<PartitionDef>> {
    let unsupported_unit = || {
        Error::new(
            8200,
            "Unsupported INTERVAL partitioning, only supports YEAR, QUARTER, MONTH, WEEK, DAY, HOUR, MINUTE and SECOND as time unit",
        )
    };
    let bad_value = || {
        Error::new(
            8200,
            "Unsupported INTERVAL partitioning: Error when generating partition values",
        )
    };
    let (first_days, first_secs) = parse_interval_datetime(first).ok_or_else(bad_value)?;
    let (last_days, last_secs) = parse_interval_datetime(last).ok_or_else(bad_value)?;
    let first_text = format_interval_datetime(first_days, first_secs);
    let last_text = format_interval_datetime(last_days, last_secs);
    let advance = |count: i64| -> Result<String> {
        let step = n * count;
        let (days, secs) = match unit {
            "SECOND" | "SECONDS" => (0, step),
            "MINUTE" | "MINUTES" => (0, step * 60),
            "HOUR" | "HOURS" => (0, step * 3600),
            "DAY" | "DAYS" => (step, 0),
            "WEEK" | "WEEKS" => (7 * step, 0),
            "MONTH" | "MONTHS" | "QUARTER" | "QUARTERS" | "YEAR" | "YEARS" => {
                let months = match unit {
                    "QUARTER" | "QUARTERS" => 3 * step,
                    "YEAR" | "YEARS" => 12 * step,
                    _ => step,
                };
                let date = first_text.split(' ').next().unwrap_or_default();
                let moved = add_months_ymd(date, months)?;
                let (d, _) = parse_interval_datetime(&moved).ok_or_else(bad_value)?;
                return Ok(format_interval_datetime(d, first_secs));
            }
            _ => return Err(unsupported_unit()),
        };
        let total = first_secs + secs;
        Ok(format_interval_datetime(
            first_days + days + total.div_euclid(86_400),
            total.rem_euclid(86_400),
        ))
    };
    let mut defs = Vec::new();
    let mut k = 0i64;
    loop {
        let cur = advance(k)?;
        if cur > last_text {
            return Err(Error::new(
                8200,
                format!(
                    "Unsupported INTERVAL: expr ({last}) not matching FIRST + n INTERVALs ({first} + n * {})",
                    interval.trim()
                ),
            ));
        }
        let mut d = PartitionDef::named(format!("P_LT_{cur}"));
        d.less_than = Some(format!("'{cur}'"));
        defs.push(d);
        if cur == last_text {
            break;
        }
        k += 1;
        if k > 10_000 {
            break;
        }
    }
    Ok(defs)
}

fn add_days_ymd(date: &str, days: i64) -> Result<String> {
    // Expect YYYY-MM-DD.
    let parts: Vec<&str> = date.split('-').collect();
    if parts.len() != 3 {
        return Err(Error::unsupported("INTERVAL date"));
    }
    let y: i32 = parts[0].parse().unwrap_or(1970);
    let m: u32 = parts[1].parse().unwrap_or(1);
    let d: u32 = parts[2].parse().unwrap_or(1);
    let days_from = ymd_to_days(y, m, d);
    let (ny, nm, nd) = days_to_ymd(days_from + days);
    Ok(format!("{ny:04}-{nm:02}-{nd:02}"))
}

fn add_months_ymd(date: &str, months: i64) -> Result<String> {
    let parts: Vec<&str> = date.split('-').collect();
    if parts.len() != 3 {
        return Err(Error::unsupported("INTERVAL date"));
    }
    let y: i32 = parts[0].parse().unwrap_or(1970);
    let m: i32 = parts[1].parse().unwrap_or(1);
    let d: u32 = parts[2].parse().unwrap_or(1);
    let total = y * 12 + (m - 1) + months as i32;
    let ny = total.div_euclid(12);
    let nm = total.rem_euclid(12) + 1;
    let max_d = days_in_month(ny, nm as u32);
    let nd = d.min(max_d);
    Ok(format!("{ny:04}-{nm:02}-{nd:02}"))
}

fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

fn ymd_to_days(y: i32, m: u32, d: u32) -> i64 {
    // Civil days from a fixed epoch (proleptic Gregorian).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u32;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era as i64) * 146097 + doe as i64 - 719468
}

fn days_to_ymd(z: i64) -> (i32, u32, u32) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = (z - era * 146097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe as i32) + (era as i32) * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

/// Consume `SUBPARTITION BY HASH|KEY (...) [SUBPARTITIONS n]`.
fn parse_optional_subpartition(bytes: &[u8], mut i: usize) -> Result<(bool, usize)> {
    i = skip_ws(bytes, i);
    if !keyword_at(bytes, i, "SUBPARTITION") {
        return Ok((false, i));
    }
    i = skip_ws(bytes, i + "SUBPARTITION".len());
    if !keyword_at(bytes, i, "BY") {
        return Err(Error::unsupported("SUBPARTITION without BY"));
    }
    i = skip_ws(bytes, i + "BY".len());
    if keyword_at(bytes, i, "HASH") {
        i = skip_ws(bytes, i + "HASH".len());
    } else if keyword_at(bytes, i, "KEY") {
        i = skip_ws(bytes, i + "KEY".len());
    } else {
        return Err(Error::unsupported("SUBPARTITION type"));
    }
    if i >= bytes.len() || bytes[i] != b'(' {
        return Err(Error::unsupported("SUBPARTITION BY expression"));
    }
    let close =
        matching_paren(bytes, i).ok_or_else(|| Error::unsupported("SUBPARTITION BY expression"))?;
    i = skip_ws(bytes, close + 1);
    if keyword_at(bytes, i, "SUBPARTITIONS") {
        i = skip_ws(bytes, i + "SUBPARTITIONS".len());
        let (n, end) = parse_u64_at(bytes, i)?;
        if n == 0 {
            return Err(Error::unsupported("SUBPARTITIONS 0"));
        }
        i = skip_ws(bytes, end);
    }
    Ok((true, i))
}

fn subpartition_mix_error() -> Error {
    // TiDB `ast.ErrSubpartition` / MySQL 1500.
    Error::new(
        1500,
        "It is only possible to mix RANGE/LIST partitioning with HASH/KEY partitioning for subpartitioning",
    )
}

/// Parse a column list or a scalar partition expression (`id % 4`, `ABS(id)`).
fn parse_partition_key(
    inner: &str,
    range_columns: bool,
    key_partition: bool,
) -> Result<(String, Vec<String>, Option<String>)> {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        // `PARTITION BY KEY ()` is legal: TiDB partitions by the primary key.
        if key_partition {
            return Ok((String::new(), Vec::new(), None));
        }
        return Err(Error::unsupported("PARTITION BY without columns"));
    }
    if range_columns {
        let columns = parse_partition_columns(trimmed, true)?;
        let column = columns[0].clone();
        return Ok((column, columns, None));
    }
    if is_partition_expr(trimmed) {
        // Validate the expression lowers; referenced columns are checked in DDL.
        let expr = parse_expr(trimmed)?;
        let mut cols = Vec::new();
        collect_expr_columns(&expr, &mut cols);
        return Ok((
            cols.first().cloned().unwrap_or_default(),
            cols,
            Some(trimmed.to_string()),
        ));
    }
    let columns = parse_partition_columns(trimmed, key_partition)?;
    let column = columns[0].clone();
    Ok((column, columns, None))
}

fn is_partition_expr(inner: &str) -> bool {
    let trimmed = inner.trim();
    // Bare numeric constant (`PARTITION BY RANGE (4)` / `HASH (4)`).
    if !trimmed.is_empty()
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'.' || b == b'-' || b == b'+')
        && trimmed.bytes().any(|b| b.is_ascii_digit())
    {
        return true;
    }
    let bytes = inner.as_bytes();
    if bytes.iter().any(|b| {
        matches!(
            b,
            b'(' | b'+' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^' | b'~' | b'!'
        )
    }) {
        return true;
    }
    // `id DIV 2` / `id MOD 2` / `id << 1` but not a bare identifier list.
    let lower = inner.to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.iter().any(|t| matches!(*t, "div" | "mod")) {
        return true;
    }
    if lower.contains('<') {
        return true;
    }
    // `id - 1` / `id-1` but not a bare identifier.
    if let Some(pos) = bytes.iter().position(|b| *b == b'-') {
        let before = &bytes[..pos];
        let after = &bytes[pos + 1..];
        if before.iter().any(|b| is_ident_byte(*b)) && after.iter().any(|b| b.is_ascii_digit()) {
            return true;
        }
    }
    false
}

fn parse_partition_columns(inner: &str, allow_list: bool) -> Result<Vec<String>> {
    if inner.trim().is_empty() {
        return Err(Error::unsupported("PARTITION BY without columns"));
    }
    if inner.contains('(') {
        return Err(Error::unsupported("partition expression"));
    }
    let names: Vec<String> = inner
        .split(',')
        .map(|p| p.trim().trim_matches('`').to_string())
        .filter(|p| !p.is_empty())
        .collect();
    if names.is_empty() {
        return Err(Error::unsupported("PARTITION BY without columns"));
    }
    if names.len() > 1 && !allow_list {
        return Err(Error::unsupported("partition expression"));
    }
    Ok(names)
}

fn collect_expr_columns(expr: &ExprNode, out: &mut Vec<String>) {
    match expr {
        ExprNode::Column(col) => {
            if !out
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&col.name))
            {
                out.push(col.name.clone());
            }
        }
        ExprNode::Binary(bin) => {
            collect_expr_columns(&bin.left, out);
            collect_expr_columns(&bin.right, out);
        }
        ExprNode::Unary(unary) => collect_expr_columns(&unary.expr, out),
        ExprNode::Func(func) => {
            for arg in &func.args {
                collect_expr_columns(arg, out);
            }
        }
        ExprNode::Cast(cast) => collect_expr_columns(&cast.expr, out),
        ExprNode::Between(between) => {
            collect_expr_columns(&between.expr, out);
            collect_expr_columns(&between.low, out);
            collect_expr_columns(&between.high, out);
        }
        ExprNode::InList(in_list) => {
            collect_expr_columns(&in_list.expr, out);
            for item in &in_list.list {
                collect_expr_columns(item, out);
            }
        }
        ExprNode::IsNull(is_null) => collect_expr_columns(&is_null.expr, out),
        ExprNode::Like(like) => {
            collect_expr_columns(&like.expr, out);
            collect_expr_columns(&like.pattern, out);
        }
        _ => {}
    }
}

/// Lower a scalar SQL expression used as a PARTITION BY key.
pub fn parse_expr(sql: &str) -> Result<ExprNode> {
    // Stored expression text (generated columns, defaults, partition keys, …)
    // must not reach the internal synthetic function namespace either.
    reject_internal_function_calls(sql)?;
    let sql = rewrite_mysql_cast_charset(sql);
    let wrapped = format!("SELECT ({sql})");
    let stmts = Parser::parse_sql(&dialect(), &wrapped).map_err(|e| {
        Error::new(
            ERR_PARSE_ERROR,
            format!("You have an error in your SQL syntax: {e}"),
        )
    })?;
    let stmt = stmts
        .first()
        .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "empty partition expression"))?;
    let ctx = ParseContext::new();
    ctx.allow_array_cast.set(true);
    let lowered = lower_statement(stmt, &ctx)?;
    let Statement::Select(select) = lowered else {
        return Err(Error::unsupported("partition expression"));
    };
    select
        .fields
        .first()
        .map(|f| f.expr.clone())
        .ok_or_else(|| Error::unsupported("partition expression"))
}

/// TiDB `ErrNotSupportedYet` message for `CAST(.. AS .. ARRAY)` used outside a
/// functional index definition.
pub const ARRAY_CAST_OUTSIDE_INDEX_MESSAGE: &str = "This version of TiDB doesn't yet support 'Use of CAST( .. AS .. ARRAY) outside of functional index in CREATE(non-SELECT)/ALTER TABLE or in general expressions'";

fn array_cast_target(target: &str) -> bool {
    target.trim().to_ascii_uppercase().ends_with("ARRAY")
}

fn check_array_cast_allowed(target: &str, ctx: &ParseContext) -> Result<()> {
    if array_cast_target(target) && !ctx.allow_array_cast.get() {
        return Err(Error::new(
            ERR_UNSUPPORTED,
            ARRAY_CAST_OUTSIDE_INDEX_MESSAGE,
        ));
    }
    Ok(())
}

fn parse_range_defs(body: &str, sql: &[u8], body_abs: usize) -> Result<Vec<PartitionDef>> {
    let mut defs = Vec::new();
    for (raw_start, raw_end) in split_top_level_ranges(body) {
        let raw = &body[raw_start..raw_end];
        let item = raw.trim();
        if item.is_empty() {
            continue;
        }
        let item_abs = body_abs + raw_start + (raw.len() - raw.trim_start().len());
        let bytes = item.as_bytes();
        let mut i = skip_ws(bytes, 0);
        if !keyword_at(bytes, i, "PARTITION") {
            return Err(Error::unsupported("RANGE partition item"));
        }
        i = skip_ws(bytes, i + "PARTITION".len());
        let name_end = skip_ident_or_quoted(bytes, i);
        let name = item[i..name_end].trim().trim_matches('`').to_string();
        i = skip_ws(bytes, name_end);
        if keyword_at(bytes, i, "DEFAULT")
            || (keyword_at(bytes, i, "VALUES")
                && keyword_at(bytes, skip_ws(bytes, i + "VALUES".len()), "IN"))
        {
            // LIST-only forms on a RANGE table (TiDB 1480).
            return Err(Error::new(
                1480,
                "Only LIST PARTITIONING can use VALUES IN in partition definition",
            ));
        }
        if !keyword_at(bytes, i, "VALUES") {
            return Err(Error::unsupported("VALUES LESS THAN"));
        }
        i = skip_ws(bytes, i + "VALUES".len());
        if !keyword_at(bytes, i, "LESS") {
            return Err(Error::unsupported("VALUES LESS THAN"));
        }
        i = skip_ws(bytes, i + "LESS".len());
        if !keyword_at(bytes, i, "THAN") {
            return Err(Error::unsupported("VALUES LESS THAN"));
        }
        i = skip_ws(bytes, i + "THAN".len());
        let bounds = parse_less_than_bounds(bytes, i, item, sql, item_abs)?;
        let less_than = bounds.first().cloned().flatten();
        let extra_bounds = if bounds.len() > 1 {
            bounds[1..].to_vec()
        } else {
            Vec::new()
        };
        // Named SUBPARTITION lists under a PARTITION are stripped with the clause.
        let opts_at = skip_named_subpartitions(bytes, after_less_than(bytes, i)?);
        let mut def = PartitionDef {
            name,
            less_than,
            extra_bounds,
            in_values: Vec::new(),
            list_default: false,
            missing_bound: false,
            values_history: false,
            comment: None,
            placement_policy: None,
        };
        // RANGE partition definitions may carry `COMMENT [=] '…'`.
        let _ = parse_partition_def_options(bytes, opts_at, &mut def)?;
        defs.push(def);
    }
    if defs.is_empty() {
        return Err(Error::unsupported("RANGE without partitions"));
    }
    Ok(defs)
}

fn after_less_than(bytes: &[u8], i: usize) -> Result<usize> {
    if keyword_at(bytes, i, "MAXVALUE") {
        return Ok(skip_ws(bytes, i + "MAXVALUE".len()));
    }
    if i >= bytes.len() || bytes[i] != b'(' {
        return Err(Error::unsupported("VALUES LESS THAN"));
    }
    let close = matching_paren(bytes, i).ok_or_else(|| Error::unsupported("LESS THAN"))?;
    Ok(skip_ws(bytes, close + 1))
}

/// Skip optional `(SUBPARTITION name, ...)` trailing a PARTITION definition.
fn skip_named_subpartitions(bytes: &[u8], i: usize) -> usize {
    let i = skip_ws(bytes, i);
    if i >= bytes.len() || bytes[i] != b'(' {
        return i;
    }
    matching_paren(bytes, i).map(|end| end + 1).unwrap_or(i)
}

/// Unescape MySQL string-literal escapes (backslash sequences and doubled
/// quotes) as TiDB does when it stores a partition bound.
fn unescape_mysql_literal(inner: &str, quote: u8) -> String {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c == quote as char && chars.peek() == Some(&(quote as char)) {
            chars.next();
            out.push(c);
            continue;
        }
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('0') => out.push('\0'),
            Some('b') => out.push('\x08'),
            Some('Z') => out.push('\x1a'),
            Some('\\') => out.push('\\'),
            Some('\'') => out.push('\''),
            Some('"') => out.push('"'),
            Some('%') => out.push_str("\\%"),
            Some('_') => out.push_str("\\_"),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Escape a stored partition string value the way `SHOW CREATE TABLE` prints it.
fn escape_mysql_literal(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("''"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            '\x1a' => out.push_str("\\Z"),
            other => out.push(other),
        }
    }
    out
}

fn decode_partition_hex(body: &str) -> Option<Vec<u8>> {
    let body = body.trim();
    if !body.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(body.len() / 2);
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let hi = (bytes[i] as char).to_digit(16)?;
        let lo = (bytes[i + 1] as char).to_digit(16)?;
        out.push((hi * 16 + lo) as u8);
        i += 2;
    }
    Some(out)
}

/// `0xAB` / `x'AB'` / `X'AB'` → raw bytes for a LIST COLUMNS literal.
fn decode_list_hex_literal(v: &str) -> Option<Vec<u8>> {
    let v = v.trim();
    let bytes = v.as_bytes();
    if let Some(body) = v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        return decode_partition_hex(body);
    }
    if bytes.len() >= 3
        && (bytes[0] == b'x' || bytes[0] == b'X')
        && bytes[1] == b'\''
        && bytes[bytes.len() - 1] == b'\''
    {
        return decode_partition_hex(&v[2..v.len() - 1]);
    }
    None
}

/// TiDB `_binary 0x<hex>` spelling (same as `sealdb_meta::binary_bound_text`).
fn format_binary_hex_bound(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(10 + bytes.len() * 2);
    out.push_str("_binary 0x");
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Canonical `'escaped'` form of a quoted or hex partition bound, or `None`
/// when the text is not a string literal.
fn canonical_string_bound(v: &str) -> Option<String> {
    let bytes = v.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\'')
            || (bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"'))
    {
        let inner = unescape_mysql_literal(&v[1..v.len() - 1], bytes[0]);
        return Some(format!("'{}'", escape_mysql_literal(&inner)));
    }
    let hex = if let Some(body) = v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        decode_partition_hex(body)
    } else if bytes.len() >= 3
        && (bytes[0] == b'x' || bytes[0] == b'X')
        && bytes[1] == b'\''
        && bytes[bytes.len() - 1] == b'\''
    {
        decode_partition_hex(&v[2..v.len() - 1])
    } else {
        None
    }?;
    Some(format!(
        "'{}'",
        escape_mysql_literal(&String::from_utf8_lossy(&hex))
    ))
}

fn parse_less_than_bounds(
    bytes: &[u8],
    i: usize,
    item: &str,
    sql: &[u8],
    item_abs: usize,
) -> Result<Vec<Option<String>>> {
    if keyword_at(bytes, i, "MAXVALUE") {
        return Ok(vec![None]);
    }
    if i >= bytes.len() || bytes[i] != b'(' {
        return Err(Error::unsupported("VALUES LESS THAN"));
    }
    let close = matching_paren(bytes, i).ok_or_else(|| Error::unsupported("LESS THAN"))?;
    let mut bounds = Vec::new();
    let mut cursor = i + 1;
    for raw in item[i + 1..close].split(',') {
        let lead = raw.len() - raw.trim_start().len();
        let bound_start = item_abs + cursor + lead;
        cursor += raw.len() + 1;
        let bound = raw.trim();
        if bound.is_empty() {
            continue;
        }
        if bound.eq_ignore_ascii_case("MAXVALUE") {
            bounds.push(None);
        } else if bound.eq_ignore_ascii_case("DEFAULT") {
            // Bare DEFAULT is only valid for LIST; RANGE rejects it as syntax.
            let end = bound_start + bound.len();
            return Err(syntax_error_at(sql, end, end));
        } else {
            // Canonicalize quoted / hex bounds so DDL and `SHOW CREATE TABLE`
            // round-trip `\'`, `0x…` and `x'…'` forms the way TiDB does.
            if let Some(canonical) = canonical_string_bound(bound) {
                bounds.push(Some(canonical));
            } else {
                bounds.push(Some(unquote_partition_bound(bound)));
            }
        }
    }
    if bounds.is_empty() {
        return Err(Error::unsupported("VALUES LESS THAN"));
    }
    Ok(bounds)
}

fn unquote_partition_bound(bound: &str) -> String {
    let bytes = bound.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        return bound[1..bound.len() - 1].to_string();
    }
    bound.to_string()
}

fn parse_list_defs(body: &str, sql: &[u8], body_abs: usize) -> Result<Vec<PartitionDef>> {
    let mut defs = Vec::new();
    for (raw_start, raw_end) in split_top_level_ranges(body) {
        let raw = &body[raw_start..raw_end];
        let item = raw.trim();
        if item.is_empty() {
            continue;
        }
        let item_abs = body_abs + raw_start + (raw.len() - raw.trim_start().len());
        let bytes = item.as_bytes();
        let mut i = skip_ws(bytes, 0);
        if !keyword_at(bytes, i, "PARTITION") {
            return Err(Error::unsupported("LIST partition item"));
        }
        i = skip_ws(bytes, i + "PARTITION".len());
        let name_end = skip_ident_or_quoted(bytes, i);
        let name = item[i..name_end].trim().trim_matches('`').to_string();
        i = skip_ws(bytes, name_end);
        if keyword_at(bytes, i, "DEFAULT") {
            let opts_at = skip_named_subpartitions(bytes, i + "DEFAULT".len());
            let mut def = PartitionDef {
                name,
                less_than: None,
                extra_bounds: Vec::new(),
                in_values: vec![ListInEntry::Default],
                list_default: true,
                missing_bound: false,
                values_history: false,
                comment: None,
                placement_policy: None,
            };
            let _ = parse_partition_def_options(bytes, opts_at, &mut def)?;
            defs.push(def);
            continue;
        }
        // Bare `PARTITION p` / `VALUES LESS THAN` — keep the def so DDL can
        // report TiDB 1479 / 1480 instead of a parse-time 1235.
        if !keyword_at(bytes, i, "VALUES") {
            let opts_at = skip_named_subpartitions(bytes, i);
            let mut def = PartitionDef {
                name,
                less_than: None,
                extra_bounds: Vec::new(),
                in_values: Vec::new(),
                list_default: false,
                missing_bound: true,
                values_history: false,
                comment: None,
                placement_policy: None,
            };
            let _ = parse_partition_def_options(bytes, opts_at, &mut def)?;
            defs.push(def);
            continue;
        }
        i = skip_ws(bytes, i + "VALUES".len());
        if keyword_at(bytes, i, "LESS") {
            i = skip_ws(bytes, i + "LESS".len());
            if !keyword_at(bytes, i, "THAN") {
                return Err(Error::unsupported("VALUES LESS THAN"));
            }
            i = skip_ws(bytes, i + "THAN".len());
            let bounds = parse_less_than_bounds(bytes, i, item, sql, item_abs)?;
            let less_than = bounds.first().cloned().flatten();
            let extra_bounds = if bounds.len() > 1 {
                bounds[1..].to_vec()
            } else {
                Vec::new()
            };
            let opts_at = skip_named_subpartitions(bytes, after_less_than(bytes, i)?);
            let mut def = PartitionDef {
                name,
                less_than,
                extra_bounds,
                in_values: Vec::new(),
                list_default: false,
                missing_bound: false,
                values_history: false,
                comment: None,
                placement_policy: None,
            };
            let _ = parse_partition_def_options(bytes, opts_at, &mut def)?;
            defs.push(def);
            continue;
        }
        if !keyword_at(bytes, i, "IN") {
            return Err(Error::unsupported("VALUES IN"));
        }
        i = skip_ws(bytes, i + "IN".len());
        if i >= bytes.len() || bytes[i] != b'(' {
            return Err(Error::unsupported("VALUES IN"));
        }
        let close = matching_paren(bytes, i).ok_or_else(|| Error::unsupported("VALUES IN"))?;
        let in_values = parse_list_in_values(&item[i + 1..close], sql, item_abs + i + 1)?;
        let opts_at = skip_named_subpartitions(bytes, close + 1);
        let mut def = PartitionDef {
            name,
            less_than: None,
            extra_bounds: Vec::new(),
            in_values,
            list_default: false,
            missing_bound: false,
            values_history: false,
            comment: None,
            placement_policy: None,
        };
        let _ = parse_partition_def_options(bytes, opts_at, &mut def)?;
        defs.push(def);
    }
    if defs.is_empty() {
        return Err(Error::unsupported("LIST without partitions"));
    }
    Ok(defs)
}

/// `PARTITION BY KEY (...)(PARTITION p0 [COMMENT '…'], …)` definition list.
/// HASH/KEY partitions have no VALUES clause, only a name plus the optional
/// COMMENT / PLACEMENT POLICY options.
fn parse_hash_key_defs(body: &str) -> Result<Vec<PartitionDef>> {
    let mut defs = Vec::new();
    for (raw_start, raw_end) in split_top_level_ranges(body) {
        let raw = &body[raw_start..raw_end];
        let item = raw.trim();
        if item.is_empty() {
            continue;
        }
        let bytes = item.as_bytes();
        let mut i = skip_ws(bytes, 0);
        if !keyword_at(bytes, i, "PARTITION") {
            return Err(Error::unsupported("HASH/KEY partition item"));
        }
        i = skip_ws(bytes, i + "PARTITION".len());
        let name_end = skip_ident_or_quoted(bytes, i);
        let name = item[i..name_end].trim().trim_matches('`').to_string();
        if name.is_empty() {
            return Err(Error::unsupported("HASH/KEY partition name"));
        }
        i = skip_ws(bytes, name_end);
        let mut def = PartitionDef::named(name);
        parse_partition_def_options(bytes, i, &mut def)?;
        defs.push(def);
    }
    if defs.is_empty() {
        return Err(Error::unsupported("HASH/KEY without partitions"));
    }
    Ok(defs)
}

fn split_defs(body: &str) -> Vec<String> {
    split_top_level_ranges_quoted(body)
        .into_iter()
        .map(|(s, e)| body[s..e].to_string())
        .collect()
}

/// Byte ranges of `body` split on depth-0 commas. Quoted literals are skipped
/// so a `)` inside a bound (`VALUES LESS THAN ('6)nvX^uj0UGxqX')`) does not
/// close the definition list early and swallow the following partitions.
fn split_top_level_ranges(body: &str) -> Vec<(usize, usize)> {
    split_top_level_ranges_quoted(body)
}

fn parse_u64_at(bytes: &[u8], i: usize) -> Result<(u64, usize)> {
    let mut end = i;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == i {
        return Err(Error::new(ERR_PARSE_ERROR, "missing PARTITIONS count"));
    }
    let n = std::str::from_utf8(&bytes[i..end])
        .map_err(|_| Error::new(ERR_PARSE_ERROR, "invalid PARTITIONS count"))?
        .parse::<u64>()
        .map_err(|_| Error::new(ERR_PARSE_ERROR, "invalid PARTITIONS count"))?;
    Ok((n, end))
}

const LOCK_OF_MARKER: &str = "__sealdb_lock_of__";
const LOCK_OF_SEP: char = '\u{001f}';

/// sqlparser's `LOCK IN SHARE MODE` grammar only accepts a single object name
/// after `OF`. TiDB accepts a comma-separated list, so encode the list into one
/// quoted identifier that [`lower_select_lock`] expands back.
fn rewrite_lock_of_list(sql: &str) -> String {
    fn parse_lock_obj_end(bytes: &[u8], start: usize) -> Option<usize> {
        let mut p = start;
        loop {
            let q = skip_ws(bytes, p);
            if q >= bytes.len() {
                return None;
            }
            if bytes[q] == b'`' {
                let mut j = q + 1;
                loop {
                    if j >= bytes.len() {
                        return None;
                    }
                    if bytes[j] == b'`' {
                        if j + 1 < bytes.len() && bytes[j + 1] == b'`' {
                            j += 2;
                        } else {
                            j += 1;
                            break;
                        }
                    } else {
                        j += 1;
                    }
                }
                p = j;
            } else {
                let s = q;
                let mut j = q;
                while j < bytes.len() && (is_ident_byte(bytes[j]) || bytes[j] == b'$') {
                    j += 1;
                }
                if j == s {
                    return None;
                }
                p = j;
            }
            let q = skip_ws(bytes, p);
            if q < bytes.len() && bytes[q] == b'.' {
                p = q + 1;
                continue;
            }
            return Some(p);
        }
    }

    fn parse_list(bytes: &[u8], start: usize) -> Option<(usize, Vec<&str>)> {
        let mut p = start;
        let mut targets = Vec::new();
        loop {
            let end = parse_lock_obj_end(bytes, p)?;
            let raw = std::str::from_utf8(&bytes[p..end]).ok()?.trim();
            targets.push(raw);
            let q = skip_ws(bytes, end);
            if q < bytes.len() && bytes[q] == b',' {
                let next = skip_ws(bytes, q + 1);
                if parse_lock_obj_end(bytes, next).is_some() {
                    p = next;
                    continue;
                }
            }
            return Some((end, targets));
        }
    }

    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' || b == b'"' || b == b'`' {
            let start = i;
            let quote = b;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && quote != b'`' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    if i + 1 < bytes.len() && bytes[i + 1] == quote {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push_str(&sql[start..i]);
            continue;
        }
        if b == b'#' {
            let start = i;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            out.push_str(&sql[start..i]);
            continue;
        }
        if b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            let start = i;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            out.push_str(&sql[start..i]);
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push_str(&sql[start..i]);
            continue;
        }
        if keyword_at(bytes, i, "FOR") {
            let after_type = skip_ws(bytes, i + 3);
            let type_len = if keyword_at(bytes, after_type, "UPDATE") {
                6
            } else if keyword_at(bytes, after_type, "SHARE") {
                5
            } else {
                0
            };
            if type_len > 0 {
                let after_of = skip_ws(bytes, after_type + type_len);
                if keyword_at(bytes, after_of, "OF") {
                    let list_start = skip_ws(bytes, after_of + 2);
                    if let Some((last_end, targets)) = parse_list(bytes, list_start)
                        && targets.len() > 1
                    {
                        out.push_str(&sql[i..list_start]);
                        out.push('`');
                        out.push_str(LOCK_OF_MARKER);
                        let joined = targets.join(&LOCK_OF_SEP.to_string());
                        out.push_str(&joined.replace('`', "``"));
                        out.push('`');
                        i = last_end;
                        continue;
                    }
                }
            }
        }
        let ch = sql[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn lower_select_lock(locks: &[LockClause]) -> Result<(SelectLock, SelectLockWait, Vec<String>)> {
    if locks.is_empty() {
        return Ok((SelectLock::None, SelectLockWait::Block, Vec::new()));
    }
    if locks.len() != 1 {
        return Err(Error::unsupported("multiple SELECT lock clauses"));
    }
    let lock = &locks[0];
    let wait = match lock.nonblock {
        Some(NonBlock::Nowait) => SelectLockWait::Nowait,
        Some(NonBlock::SkipLocked) => SelectLockWait::SkipLocked,
        None => SelectLockWait::Block,
    };
    let kind = match lock.lock_type {
        LockType::Update => SelectLock::ForUpdate,
        LockType::Share => SelectLock::ForShare,
    };
    let mut lock_of = Vec::new();
    for name in lock.of.iter() {
        let parts: Vec<&str> = name
            .0
            .iter()
            .filter_map(|part| match part {
                sqlparser::ast::ObjectNamePart::Identifier(ident) => Some(ident.value.as_str()),
                _ => None,
            })
            .collect();
        if parts.len() == 1
            && let Some(rest) = parts[0].strip_prefix(LOCK_OF_MARKER)
        {
            for target in rest.split(LOCK_OF_SEP) {
                if !target.is_empty() {
                    lock_of.push(target.to_string());
                }
            }
            continue;
        }
        if !parts.is_empty() {
            lock_of.push(parts.join("."));
        }
    }
    Ok((kind, wait, lock_of))
}

fn lower_query_stmt(query: &Query, ctx: &ParseContext) -> Result<Statement> {
    let with = lower_with(query.with.as_ref(), ctx)?;
    match query.body.as_ref() {
        SetExpr::Select(_) => Ok(Statement::Select(lower_query(query, ctx)?)),
        SetExpr::SetOperation { .. } => {
            let mut set = lower_set_opr(query, ctx)?;
            set.with = with;
            Ok(Statement::SetOpr(set))
        }
        SetExpr::Query(inner) => {
            if with.is_some() && inner.with.is_some() {
                return Err(Error::unsupported("nested WITH"));
            }
            // `(set_op) ORDER BY … LIMIT n`: parentheses are a Query wrapper;
            // ORDER BY / LIMIT live on the outer query and must survive unwrap.
            let mut stmt = lower_query_stmt(inner, ctx)?;
            attach_dml_with(&mut stmt, with)?;
            attach_outer_order_limit(&mut stmt, query, ctx)?;
            Ok(stmt)
        }
        SetExpr::Insert(stmt) | SetExpr::Update(stmt) | SetExpr::Delete(stmt) => {
            let mut lowered = lower_statement(stmt, ctx)?;
            attach_dml_with(&mut lowered, with)?;
            Ok(lowered)
        }
        // TiDB's `((VALUES ROW ()) ORDER BY 1)` resolves VALUES as a derived
        // table with an empty name and reports it as unknown (1051).
        SetExpr::Values(_) => Err(Error::new(sealdb_errno::ERR_BAD_TABLE, "Unknown table ''")),
        other => Err(Error::new(
            ERR_UNSUPPORTED,
            format!("query body {:?} is not available in this phase", other),
        )),
    }
}

/// Attach a statement-level `WITH` to INSERT/UPDATE/DELETE (and SELECT).
fn attach_dml_with(stmt: &mut Statement, with: Option<WithClause>) -> Result<()> {
    let Some(with) = with else {
        return Ok(());
    };
    match stmt {
        Statement::Select(select) if select.with.is_none() => select.with = Some(with),
        Statement::SetOpr(set) if set.with.is_none() => set.with = Some(with),
        Statement::Insert(insert) if insert.with.is_none() => {
            if let Some(select) = insert.select.as_mut() {
                if select.with.is_none() {
                    select.with = Some(with.clone());
                } else {
                    return Err(Error::unsupported("nested WITH"));
                }
            }
            insert.with = Some(with);
        }
        Statement::Update(update) if update.with.is_none() => update.with = Some(with),
        Statement::Delete(delete) if delete.with.is_none() => delete.with = Some(with),
        Statement::Select(_)
        | Statement::SetOpr(_)
        | Statement::Insert(_)
        | Statement::Update(_)
        | Statement::Delete(_) => return Err(Error::unsupported("nested WITH")),
        _ => return Err(Error::unsupported("WITH on non-SELECT")),
    }
    Ok(())
}

fn lower_set_opr(query: &Query, ctx: &ParseContext) -> Result<SetOprStmt> {
    let (mut first, mut rest) = flatten_set_expr(query.body.as_ref(), ctx)?;
    let (limit, offset) = lower_limit(query.limit_clause.as_ref())?;
    // `a UNION b FOR UPDATE` locks rows read by every arm (TiDB places the
    // locking option on the whole union).
    let (lock, lock_wait, lock_of) = lower_select_lock(&query.locks)?;
    if lock != SelectLock::None {
        first.lock = lock;
        first.lock_wait = lock_wait;
        first.lock_of = lock_of.clone();
        for (_, arm) in &mut rest {
            arm.lock = lock;
            arm.lock_wait = lock_wait;
            arm.lock_of = lock_of.clone();
        }
    }
    Ok(SetOprStmt {
        first,
        rest,
        order_by: lower_order_by(query.order_by.as_ref(), ctx)?,
        limit,
        offset,
        with: None,
        text: query.to_string(),
    })
}

/// Apply outer-query `ORDER BY` / `LIMIT` onto a statement lowered from an
/// inner parenthesized body (`(SELECT…UNION…) ORDER BY a LIMIT 2`).
fn attach_outer_order_limit(stmt: &mut Statement, outer: &Query, ctx: &ParseContext) -> Result<()> {
    let (limit, offset) = lower_limit(outer.limit_clause.as_ref())?;
    let order_by = lower_order_by(outer.order_by.as_ref(), ctx)?;
    if limit.is_none() && offset.is_none() && order_by.is_empty() {
        return Ok(());
    }
    match stmt {
        Statement::SetOpr(set) => {
            if set.order_by.is_empty() {
                set.order_by = order_by;
            }
            if set.limit.is_none() {
                set.limit = limit;
            }
            if set.offset.is_none() {
                set.offset = offset;
            }
        }
        Statement::Select(select) => {
            if select.order_by.is_empty() {
                select.order_by = order_by;
            }
            if select.limit.is_none() {
                select.limit = limit;
            }
            if select.offset.is_none() {
                select.offset = offset;
            }
        }
        _ => {}
    }
    Ok(())
}

fn lower_with(with: Option<&With>, ctx: &ParseContext) -> Result<Option<WithClause>> {
    let Some(with) = with else {
        return Ok(None);
    };
    let mut names = Vec::new();
    let mut ctes = Vec::with_capacity(with.cte_tables.len());
    for cte in &with.cte_tables {
        let lowered = lower_cte(cte, with.recursive, ctx)?;
        if names
            .iter()
            .any(|name: &String| name.eq_ignore_ascii_case(&lowered.name))
        {
            return Err(Error::unsupported("duplicate CTE name"));
        }
        names.push(lowered.name.clone());
        ctes.push(lowered);
    }
    Ok(Some(WithClause {
        is_recursive: with.recursive,
        ctes,
    }))
}

/// Does `select` read table `name` anywhere in its FROM / JOIN tree?
fn select_references_table(select: &SelectStmt, name: &str) -> bool {
    // TiDB counts a reference at any depth when it splits the body, so
    // `select * from (select * from cte) c1` is a recursive arm (errno 3577).
    select.references_table_nested(name)
}

/// Whether the arm's own `WITH` defines `name`, so its self-reference is not a
/// recursive one (`WITH RECURSIVE cte AS (WITH cte AS (…) SELECT …)`).
fn arm_shadows_cte(select: &SelectStmt, name: &str) -> bool {
    select.shadows_cte(name)
}

/// Lower a `WITH` item. Recursive CTEs must be `seed UNION [ALL] recursive_arm`.
/// Nested WITH on the CTE body is kept on the seed select (scoped; may shadow).
fn lower_cte(cte: &Cte, recursive: bool, ctx: &ParseContext) -> Result<CommonTableExpression> {
    if cte.from.is_some() {
        return Err(Error::unsupported("CTE FROM clause"));
    }
    let nested_with = if let Some(inner) = cte.query.with.as_ref() {
        lower_with(Some(inner), ctx)?
    } else {
        None
    };
    // Strip WITH before lowering the body so lower_query does not re-attach it.
    let mut query_ast = cte.query.clone();
    query_ast.with = None;
    let (mut query, recursive_arm, recursive_rest, set_rest, limit, offset) = match query_ast
        .body
        .as_ref()
    {
        SetExpr::Select(_) => {
            let mut q = lower_query(&query_ast, ctx)?;
            // The body LIMIT/OFFSET belongs to the CTE (applied once by
            // CTEExec), not to the seed SELECT as well.
            let limit = q.limit.take();
            let offset = q.offset.take();
            (q, None, Vec::new(), Vec::new(), limit, offset)
        }
        SetExpr::SetOperation { .. } if recursive => {
            let set = lower_set_opr(&query_ast, ctx)?;
            let name = cte.alias.name.value.clone();
            // TiDB `buildRecursiveCTE`: the body is split at the first arm that
            // references the CTE itself — earlier arms form the seed, the rest
            // (all UNION / UNION ALL) form the recursive part.
            let mut arms: Vec<(Option<SetOprType>, SelectStmt)> =
                Vec::with_capacity(set.rest.len() + 1);
            arms.push((None, set.first));
            arms.extend(set.rest.into_iter().map(|(op, select)| (Some(op), select)));
            let split = arms
                .iter()
                .position(|(_, select)| select_references_table(select, &name));
            let Some(split) = split else {
                // No arm references the CTE: a `WITH RECURSIVE` body that is a
                // plain set operation (TiDB treats it as non-recursive).
                let mut iter = arms.into_iter();
                let (_, seed) = iter.next().expect("seed arm");
                let rest = iter.map(|(op, select)| (op.expect("non-first arm"), select));
                return Ok(CommonTableExpression {
                    name,
                    query: Box::new(seed),
                    col_name_list: cte
                        .alias
                        .columns
                        .iter()
                        .map(|col| col.name.value.clone())
                        .collect(),
                    recursive: None,
                    recursive_rest: Vec::new(),
                    set_rest: rest.collect(),
                    materialize: match cte.materialized {
                        Some(CteAsMaterialized::Materialized) => CteMaterialize::Materialized,
                        Some(CteAsMaterialized::NotMaterialized) => CteMaterialize::NotMaterialized,
                        None => CteMaterialize::Default,
                    },
                    limit: set.limit,
                    offset: set.offset,
                    derived: false,
                    from_view: false,
                });
            };
            // TiDB: when the very first arm already names the CTE (e.g. a
            // same-name nested WITH shadows it), the first arm still acts as
            // the seed and every later arm is recursive; binding then reports
            // the shadowing mismatch (errno 1054).
            let split = if split == 0 {
                // The CTE body's own `WITH` (attached to the seed below) may be
                // what shadows the name, so the first arm's text alone cannot
                // tell us.
                let shadowed_by_body_with = nested_with
                    .as_ref()
                    .is_some_and(|with| with.find(&name).is_some());
                if !arm_shadows_cte(&arms[0].1, &name) && !shadowed_by_body_with {
                    return Err(Error::new(
                        ERR_CTE_RECURSIVE_REQUIRES_NONRECURSIVE_FIRST,
                        format!(
                            "Recursive Common Table Expression '{name}' should have one or more non-recursive query blocks followed by one or more recursive ones"
                        ),
                    ));
                }
                1
            } else {
                split
            };
            // The operator joining the seed to the recursive part must be a
            // UNION; a later non-union arm (or one that skips the CTE) is
            // rejected the same way as an empty seed.
            if let Some(op) = arms[split].0
                && !matches!(op, SetOprType::Union | SetOprType::UnionAll)
            {
                return Err(Error::unsupported(format!(
                    "{} between seed part and recursive part, hint: The operator between seed part and recursive part must bu UNION[DISTINCT] or UNION ALL",
                    op.restore()
                )));
            }
            for (op, select) in arms.iter().skip(split + 1) {
                if let Some(op) = op
                    && !matches!(op, SetOprType::Union | SetOprType::UnionAll)
                {
                    return Err(Error::unsupported(format!(
                        "{} between recursive part's selects, hint: The operator between recursive part's selects must bu UNION[DISTINCT] or UNION ALL",
                        op.restore()
                    )));
                }
                if !select.references_table_nested(&name) {
                    return Err(Error::new(
                        ERR_CTE_RECURSIVE_REQUIRES_NONRECURSIVE_FIRST,
                        format!(
                            "Recursive Common Table Expression '{name}' should have one or more non-recursive query blocks followed by one or more recursive ones"
                        ),
                    ));
                }
            }
            let mut arms = arms.into_iter();
            let (_, seed) = arms.next().expect("seed arm");
            let set_rest: Vec<(SetOprType, SelectStmt)> = arms
                .by_ref()
                .take(split - 1)
                .map(|(op, select)| (op.expect("non-first arm"), select))
                .collect();
            let (op, rec) = arms.next().expect("recursive arm");
            let first_rec = (op.expect("recursive arm op"), rec);
            let recursive_rest: Vec<(SetOprType, SelectStmt)> = arms
                .map(|(op, select)| (op.expect("non-first arm"), select))
                .collect();
            if !matches!(first_rec.0, SetOprType::Union | SetOprType::UnionAll)
                || recursive_rest
                    .iter()
                    .any(|(op, _)| !matches!(op, SetOprType::Union | SetOprType::UnionAll))
            {
                return Err(Error::unsupported(
                    "recursive CTE requires UNION / UNION ALL arms",
                ));
            }
            (
                seed,
                Some(first_rec),
                recursive_rest,
                set_rest,
                set.limit,
                set.offset,
            )
        }
        SetExpr::SetOperation { .. } => {
            let set = lower_set_opr(&query_ast, ctx)?;
            (set.first, None, Vec::new(), set.rest, set.limit, set.offset)
        }
        other => return Err(Error::unsupported(format!("CTE body {other}"))),
    };
    match (&mut query.with, nested_with) {
        (Some(existing), Some(mut nested)) => {
            nested.is_recursive |= existing.is_recursive;
            nested.ctes.append(&mut existing.ctes);
            query.with = Some(nested);
        }
        (None, Some(nested)) => {
            query.with = Some(nested);
        }
        _ => {}
    }
    Ok(CommonTableExpression {
        name: cte.alias.name.value.clone(),
        query: Box::new(query),
        col_name_list: cte
            .alias
            .columns
            .iter()
            .map(|col| col.name.value.clone())
            .collect(),
        recursive: recursive_arm,
        recursive_rest,
        set_rest,
        materialize: match cte.materialized {
            Some(CteAsMaterialized::Materialized) => CteMaterialize::Materialized,
            Some(CteAsMaterialized::NotMaterialized) => CteMaterialize::NotMaterialized,
            None => CteMaterialize::Default,
        },
        limit,
        offset,
        derived: false,
        from_view: false,
    })
}

/// Flatten a set-operation tree, including parenthesized operands, into a
/// left-deep `(first, rest)` list. Mixed-operator parentheses are evaluated
/// left-to-right (INTERSECT-tighter-than-UNION stays a later leftover).
fn flatten_set_expr(
    expr: &SetExpr,
    ctx: &ParseContext,
) -> Result<(SelectStmt, Vec<(SetOprType, SelectStmt)>)> {
    match expr {
        // Keep LIMIT/ORDER BY on `(SELECT … LIMIT n)` — do not peel before lower.
        SetExpr::Query(query) => match query.body.as_ref() {
            SetExpr::SetOperation { .. } => flatten_set_expr(query.body.as_ref(), ctx),
            _ => Ok((lower_query(query, ctx)?, Vec::new())),
        },
        SetExpr::SetOperation {
            left,
            op,
            set_quantifier,
            right,
        } => {
            let tp = map_set_opr(*op, *set_quantifier)?;
            // Parentheses on either side keep their own grouping scope
            // (`(a UNION ALL b) INTERSECT c` must not flatten into
            // `a UNION ALL b INTERSECT c`, which INTERSECT-precedence would
            // then rewrite to `a UNION ALL (b ∩ c)`).
            if let SetExpr::Query(group) = left.as_ref()
                && matches!(group.body.as_ref(), SetExpr::SetOperation { .. })
            {
                let first = isolate_setopr_group(group, ctx)?;
                if let SetExpr::Query(right_group) = right.as_ref()
                    && matches!(right_group.body.as_ref(), SetExpr::SetOperation { .. })
                    && set_group_needs_isolation(tp, right_group.body.as_ref())
                {
                    return Ok((first, vec![(tp, isolate_setopr_group(right_group, ctx)?)]));
                }
                let right_arm = lower_set_operand(right, ctx)?;
                return Ok((first, vec![(tp, right_arm)]));
            }
            let (first, mut rest) = flatten_set_expr(left, ctx)?;
            // `a UNION (b UNION ALL c)` is not the same left-deep chain as
            // `a UNION b UNION ALL c`. Keep a parenthesized set-op group as an
            // isolated operand whenever its grouping changes the set algebra.
            if let SetExpr::Query(group) = right.as_ref()
                && matches!(group.body.as_ref(), SetExpr::SetOperation { .. })
                && set_group_needs_isolation(tp, group.body.as_ref())
            {
                rest.push((tp, isolate_setopr_group(group, ctx)?));
                return Ok((first, rest));
            }
            let (right_first, right_rest) = flatten_set_expr(right, ctx)?;
            rest.push((tp, right_first));
            rest.extend(right_rest);
            Ok((first, rest))
        }
        _ => Ok((lower_set_operand(expr, ctx)?, Vec::new())),
    }
}

/// Whether a parenthesized set-op operand must keep its own grouping scope.
///
/// Union-all is associative, so `a UNION ALL (b UNION ALL c)` may flatten.
/// Any distinct operator (UNION / EXCEPT / INTERSECT) breaks associativity and
/// the parenthesized group is lowered to a synthetic derived CTE instead.
fn set_group_needs_isolation(outer: SetOprType, body: &SetExpr) -> bool {
    !matches!(outer, SetOprType::UnionAll) || set_body_has_distinct(body)
}

fn set_body_has_distinct(expr: &SetExpr) -> bool {
    match expr {
        SetExpr::SetOperation {
            left,
            op,
            set_quantifier,
            right,
        } => {
            !matches!(map_set_opr(*op, *set_quantifier), Ok(SetOprType::UnionAll))
                || set_body_has_distinct(left)
                || set_body_has_distinct(right)
        }
        SetExpr::Query(query) => set_body_has_distinct(query.body.as_ref()),
        _ => false,
    }
}

/// Lower a parenthesized set operation as a standalone arm by folding it into a
/// derived CTE (`SELECT * FROM __sealdb_setopr_N`), so the executor evaluates
/// the group before the enclosing operator sees its rows. The group's own WITH
/// stays scoped to its arms (e.g. `UNION (WITH cte2 AS … SELECT …)`).
fn isolate_setopr_group(query: &Query, ctx: &ParseContext) -> Result<SelectStmt> {
    if query.order_by.is_some() {
        return Err(Error::unsupported(
            "ORDER BY on a parenthesized set operation",
        ));
    }
    let set = lower_set_opr(query, ctx)?;
    let group_with = lower_with(query.with.as_ref(), ctx)?;
    let name = next_setopr_group_name();
    let mut seed = set.first;
    let mut rest = set.rest;
    if let Some(with) = group_with {
        if seed.with.is_none() {
            seed.with = Some(with.clone());
        }
        for (_, arm) in rest.iter_mut() {
            if arm.with.is_none() {
                arm.with = Some(with.clone());
            }
        }
    }
    let cte = CommonTableExpression {
        name: name.clone(),
        query: Box::new(seed),
        col_name_list: Vec::new(),
        recursive: None,
        recursive_rest: Vec::new(),
        set_rest: rest,
        // TiDB merges parenthesized set operations into the enclosing plan.
        materialize: CteMaterialize::NotMaterialized,
        limit: set.limit,
        offset: set.offset,
        derived: true,
        from_view: false,
    };
    Ok(SelectStmt {
        fields: vec![SelectField {
            hidden: false,
            expr: ExprNode::Value(ValueExpr {
                datum: Datum::Bytes(b"*".to_vec()),
            }),
            as_name: None,
            orig_text: None,
        }],
        from: Some(TableName::new(None, name)),
        joins: Vec::new(),
        from_item: None,
        selection: None,
        group_by: Vec::new(),
        with_rollup: false,
        having: None,
        order_by: Vec::new(),
        named_windows: Vec::new(),
        limit: None,
        offset: None,
        distinct: false,
        lock: SelectLock::None,
        lock_wait: SelectLockWait::Block,
        lock_of: Vec::new(),
        with: Some(WithClause {
            is_recursive: false,
            ctes: vec![cte],
        }),
        text: String::new(),
        synthesized: false,
        into_outfile: false,
    })
}

fn next_setopr_group_name() -> String {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("__sealdb_setopr_{n}")
}

/// Peel parenthesized `Query` wrappers so `(SELECT …)` and
/// `(SELECT … UNION SELECT …)` flatten as ordinary set operands.
fn unwrap_set_query(expr: &SetExpr) -> &SetExpr {
    match expr {
        SetExpr::Query(query) => unwrap_set_query(query.body.as_ref()),
        other => other,
    }
}

fn lower_set_operand(expr: &SetExpr, ctx: &ParseContext) -> Result<SelectStmt> {
    // Prefer `lower_query` for parenthesized operands so LIMIT/ORDER BY on
    // `(SELECT … LIMIT n)` is preserved (TiDB recursive CTE 1235).
    match expr {
        SetExpr::Query(query) => return lower_query(query, ctx),
        SetExpr::Select(select) => {
            return lower_select(
                select,
                None,
                None,
                None,
                SelectLock::None,
                SelectLockWait::Block,
                Vec::new(),
                select.to_string(),
                ctx,
            );
        }
        _ => {}
    }
    match unwrap_set_query(expr) {
        SetExpr::Select(select) => lower_select(
            select,
            None,
            None,
            None,
            SelectLock::None,
            SelectLockWait::Block,
            Vec::new(),
            select.to_string(),
            ctx,
        ),
        SetExpr::Query(query) => lower_query(query, ctx),
        other => Err(Error::unsupported(format!("UNION operand {other}"))),
    }
}

fn map_set_opr(op: SetOperator, quantifier: SetQuantifier) -> Result<SetOprType> {
    match (op, quantifier) {
        (SetOperator::Union, SetQuantifier::All) => Ok(SetOprType::UnionAll),
        (SetOperator::Union, SetQuantifier::None | SetQuantifier::Distinct) => {
            Ok(SetOprType::Union)
        }
        (SetOperator::Except, SetQuantifier::All) => Ok(SetOprType::ExceptAll),
        (SetOperator::Except, SetQuantifier::None | SetQuantifier::Distinct) => {
            Ok(SetOprType::Except)
        }
        (SetOperator::Intersect, SetQuantifier::All) => Ok(SetOprType::IntersectAll),
        (SetOperator::Intersect, SetQuantifier::None | SetQuantifier::Distinct) => {
            Ok(SetOprType::Intersect)
        }
        (SetOperator::Minus, SetQuantifier::All) => Ok(SetOprType::ExceptAll),
        (SetOperator::Minus, SetQuantifier::None | SetQuantifier::Distinct) => {
            Ok(SetOprType::Except)
        }
        (_, other) => Err(Error::unsupported(format!("UNION {other}"))),
    }
}

fn lower_query(query: &Query, ctx: &ParseContext) -> Result<SelectStmt> {
    match query.body.as_ref() {
        SetExpr::Select(select) => {
            let (limit, offset) = lower_limit(query.limit_clause.as_ref())?;
            let (lock, lock_wait, lock_of) = lower_select_lock(&query.locks)?;
            let mut stmt = lower_select(
                select,
                query.order_by.as_ref(),
                limit,
                offset,
                lock,
                lock_wait,
                lock_of,
                query.to_string(),
                ctx,
            )?;
            let derived = stmt.with.take().map(|with| with.ctes).unwrap_or_default();
            stmt.with = merge_with_ctes(lower_with(query.with.as_ref(), ctx)?, derived)?;
            Ok(stmt)
        }
        // `(SELECT …)` / `((SELECT … UNION …))`: unwrap the parens.
        SetExpr::Query(inner) => lower_query(inner, ctx),
        // UNION in FROM derived table still uses this path.
        other => Err(Error::new(
            ERR_UNSUPPORTED,
            format!("query body {:?} is not available in this phase", other),
        )),
    }
}

/// Strip `SetExpr::Query` (parenthesized) wrappers to reach the real body.
fn unparenthesized_query(query: &Query) -> &Query {
    let mut current = query;
    while let SetExpr::Query(inner) = current.body.as_ref() {
        current = inner;
    }
    current
}

/// Lower a subquery body that may be either SELECT or a set operation.
fn lower_result_set(query: &Query, ctx: &ParseContext) -> Result<ResultSetNode> {
    match query.body.as_ref() {
        SetExpr::Select(_) => Ok(ResultSetNode::Select(lower_query(query, ctx)?)),
        SetExpr::SetOperation { .. } => {
            let mut set = lower_set_opr(query, ctx)?;
            set.with = lower_with(query.with.as_ref(), ctx)?;
            Ok(ResultSetNode::SetOpr(set))
        }
        SetExpr::Query(inner) => lower_result_set(inner, ctx),
        other => Err(Error::unsupported(format!("subquery body {other}"))),
    }
}

#[allow(clippy::too_many_arguments)]
fn lower_select(
    select: &sqlparser::ast::Select,
    order_by: Option<&sqlparser::ast::OrderBy>,
    limit: Option<u64>,
    offset: Option<u64>,
    lock: SelectLock,
    lock_wait: SelectLockWait,
    lock_of: Vec<String>,
    text: String,
    ctx: &ParseContext,
) -> Result<SelectStmt> {
    let saved_dups = std::mem::take(&mut *ctx.oracle_dup_derived.borrow_mut());
    let saved_counter = std::mem::take(&mut *ctx.oracle_dup_counter.borrow_mut());
    if ctx.oracle_mode.get() {
        let mut counts = HashMap::new();
        collect_derived_aliases(&select.from, &mut counts);
        let dups: Vec<String> = counts
            .into_iter()
            .filter(|(_, count)| *count > 1)
            .map(|(name, _)| name)
            .collect();
        *ctx.oracle_dup_derived.borrow_mut() = dups;
    }
    let result = lower_select_inner(
        select, order_by, limit, offset, lock, lock_wait, lock_of, text, ctx,
    );
    *ctx.oracle_dup_derived.borrow_mut() = saved_dups;
    *ctx.oracle_dup_counter.borrow_mut() = saved_counter;
    result
}

#[allow(clippy::too_many_arguments)]
fn lower_select_inner(
    select: &sqlparser::ast::Select,
    order_by: Option<&sqlparser::ast::OrderBy>,
    limit: Option<u64>,
    offset: Option<u64>,
    lock: SelectLock,
    lock_wait: SelectLockWait,
    lock_of: Vec<String>,
    text: String,
    ctx: &ParseContext,
) -> Result<SelectStmt> {
    let windows = lower_named_windows(&select.named_window, ctx)?;
    let mut fields = select
        .projection
        .iter()
        .map(|x| lower_select_item(x, ctx))
        .collect::<Result<Vec<_>>>()?;
    for field in &mut fields {
        resolve_named_window(&mut field.expr, &windows)?;
    }
    let (from, joins, from_item, derived) = lower_from(&select.from, ctx)?;
    let selection = select
        .selection
        .as_ref()
        .map(|x| lower_expr(x, ctx))
        .transpose()?;
    let having = select
        .having
        .as_ref()
        .map(|x| lower_expr(x, ctx))
        .transpose()?;
    let (group_by, with_rollup) = lower_group_by(&select.group_by, ctx)?;
    let order_by = lower_order_by(order_by, ctx)?;
    let distinct = matches!(select.distinct, Some(SqlDistinct::Distinct));
    Ok(SelectStmt {
        fields,
        from,
        joins,
        from_item,
        selection,
        group_by,
        with_rollup,
        having,
        order_by,
        named_windows: windows,
        limit,
        offset,
        distinct,
        lock,
        lock_wait,
        lock_of,
        with: with_from_derived(derived),
        text,
        synthesized: false,
        into_outfile: false,
    })
}

/// Turn flattened FROM-subquery CTEs into a WITH clause (empty → None).
fn with_from_derived(ctes: Vec<CommonTableExpression>) -> Option<WithClause> {
    if ctes.is_empty() {
        None
    } else {
        Some(WithClause {
            is_recursive: false,
            ctes,
        })
    }
}

/// Append derived-table CTEs after an existing WITH list.
fn merge_with_ctes(
    with: Option<WithClause>,
    extra: Vec<CommonTableExpression>,
) -> Result<Option<WithClause>> {
    if extra.is_empty() {
        return Ok(with);
    }
    let mut with = with.unwrap_or(WithClause {
        is_recursive: false,
        ctes: Vec::new(),
    });
    for cte in extra {
        if let Some(existing) = with.find(&cte.name) {
            // Sibling scopes may each contain a derived table with the same
            // alias and definition; the flattened CTE list can share one copy.
            if existing.derived
                && cte.derived
                && existing.query.text == cte.query.text
                && existing.col_name_list == cte.col_name_list
            {
                continue;
            }
            return Err(Error::new(
                1066,
                format!("Not unique table/alias: '{}'", cte.name),
            ));
        }
        with.ctes.push(cte);
    }
    Ok(Some(with))
}

/// Dummy `ON 1` for CROSS JOIN / comma join, which have no real join predicate.
/// Placeholder `ON` condition for a join without an explicit condition
/// (`true` from sqlparser or the `1` synthesized by the lowering pass).
fn is_true_placeholder(expr: &ExprNode) -> bool {
    matches!(
        expr,
        ExprNode::Value(v)
            if matches!(v.datum, Datum::I64(1) | Datum::U64(1) | Datum::Bool(true))
    )
}

fn true_expr() -> ExprNode {
    ExprNode::Value(ValueExpr {
        datum: Datum::I64(1),
    })
}

/// `(leftmost table, left-deep join chain, bushy from item, derived CTEs)`.
type LoweredFrom = (
    Option<TableName>,
    Vec<Join>,
    Option<crate::ast::FromItem>,
    Vec<CommonTableExpression>,
);

/// Lower FROM into the leftmost table plus a left-deep join chain.
/// Comma-separated table lists become CROSS JOIN steps.
/// Derived tables (`FROM (SELECT ...) alias`) flatten into CTEs.
fn lower_from(from: &[TableWithJoins], ctx: &ParseContext) -> Result<LoweredFrom> {
    if from.is_empty() {
        return Ok((None, Vec::new(), None, Vec::new()));
    }
    // TiDB accepts a lone derived table without an alias in a simple FROM
    // (`SELECT * FROM (SELECT ... UNION ALL SELECT ...) ORDER BY ...`), while
    // a comma list still requires aliases (handled by the ordinary path).
    if from.len() == 1
        && from[0].joins.is_empty()
        && matches!(&from[0].relation, TableFactor::Derived { alias: None, .. })
    {
        let previous = ctx.allow_derived_without_alias.replace(true);
        let lowered = lower_table_with_joins(&from[0], ctx);
        ctx.allow_derived_without_alias.set(previous);
        return lowered.map(|(first, joins, ctes)| (Some(first), joins, None, ctes));
    }
    // Prefer bushy FromItem when NestedJoin appears (paren join groups).
    if from_has_nested_join(from) {
        let (item, ctes) = lower_from_item_list(from, ctx)?;
        let tables = item.tables();
        let first = tables.first().map(|t| (*t).clone());
        let joins = flatten_from_item_joins(&item);
        return Ok((first, joins, Some(item), ctes));
    }
    let (first, mut joins, mut ctes) = lower_table_with_joins(&from[0], ctx)?;
    let mut prev = joins
        .last()
        .map(|j| j.right.clone())
        .unwrap_or_else(|| first.clone());
    for extra in &from[1..] {
        let (right, extra_joins, extra_ctes) = lower_table_with_joins(extra, ctx)?;
        ctes.extend(extra_ctes);
        joins.push(Join {
            left: prev,
            right: right.clone(),
            tp: JoinType::Cross,
            on: true_expr(),
            using_cols: Vec::new(),
            natural: false,
            straight: false,
        });
        joins.extend(extra_joins);
        prev = joins.last().map(|j| j.right.clone()).unwrap_or(right);
    }
    Ok((Some(first), joins, None, ctes))
}

fn from_has_nested_join(from: &[TableWithJoins]) -> bool {
    from.iter().any(|twj| {
        factor_has_nested(&twj.relation) || twj.joins.iter().any(|j| factor_has_nested(&j.relation))
    })
}

fn factor_has_nested(factor: &TableFactor) -> bool {
    matches!(factor, TableFactor::NestedJoin { .. })
}

fn lower_from_item_list(
    from: &[TableWithJoins],
    ctx: &ParseContext,
) -> Result<(crate::ast::FromItem, Vec<CommonTableExpression>)> {
    let (mut item, mut ctes) = lower_table_with_joins_item(&from[0], ctx)?;
    for extra in &from[1..] {
        let (right, extra_ctes) = lower_table_with_joins_item(extra, ctx)?;
        ctes.extend(extra_ctes);
        item = crate::ast::FromItem::Join {
            left: Box::new(item),
            right: Box::new(right),
            tp: JoinType::Cross,
            on: true_expr(),
            using_cols: Vec::new(),
            natural: false,
        };
    }
    Ok((item, ctes))
}

/// Reject LATERAL forms TiDB does not support yet (Error 3809).
fn validate_lateral_join(tp: &JoinType, using_cols: &[String], natural: bool) -> Result<()> {
    if natural {
        return Err(Error::new(
            ERR_INVALID_LATERAL_JOIN,
            "Invalid use of LATERAL: NATURAL JOIN is not supported with LATERAL",
        ));
    }
    if !using_cols.is_empty() {
        return Err(Error::new(
            ERR_INVALID_LATERAL_JOIN,
            "Invalid use of LATERAL: USING clause is not supported with LATERAL",
        ));
    }
    match tp {
        JoinType::LeftOuter => Err(Error::new(
            ERR_INVALID_LATERAL_JOIN,
            "Invalid use of LATERAL: LEFT JOIN is not supported with LATERAL",
        )),
        JoinType::RightOuter => Err(Error::new(
            ERR_INVALID_LATERAL_JOIN,
            "Invalid use of LATERAL: RIGHT JOIN is not supported with LATERAL",
        )),
        _ => Ok(()),
    }
}

fn lower_table_with_joins_item(
    table: &TableWithJoins,
    ctx: &ParseContext,
) -> Result<(crate::ast::FromItem, Vec<CommonTableExpression>)> {
    let (mut left, mut ctes) = table_factor_item(&table.relation, ctx)?;
    for join in &table.joins {
        let (right, right_ctes) = table_factor_item(&join.relation, ctx)?;
        ctes.extend(right_ctes);
        // USING columns resolve to the first table of each side that exposes
        // them (TiDB visibility rules). With a nested left side such as
        // `(t1 NATURAL JOIN t2) JOIN t3 USING (c)`, `c` comes from `t1`, not
        // from the last table of the left subtree.
        let left_name = left.tables().first().map(|t| (*t).clone());
        let right_name = right.tables().first().map(|t| (*t).clone());
        let (tp, on, using_cols, natural) = match &join.join_operator {
            JoinOperator::Join(JoinConstraint::On(expr))
            | JoinOperator::Inner(JoinConstraint::On(expr))
            | JoinOperator::StraightJoin(JoinConstraint::On(expr)) => {
                (JoinType::Inner, lower_expr(expr, ctx)?, Vec::new(), false)
            }
            JoinOperator::Left(JoinConstraint::On(expr))
            | JoinOperator::LeftOuter(JoinConstraint::On(expr)) => (
                JoinType::LeftOuter,
                lower_expr(expr, ctx)?,
                Vec::new(),
                false,
            ),
            JoinOperator::Right(JoinConstraint::On(expr))
            | JoinOperator::RightOuter(JoinConstraint::On(expr)) => (
                JoinType::RightOuter,
                lower_expr(expr, ctx)?,
                Vec::new(),
                false,
            ),
            JoinOperator::CrossJoin(JoinConstraint::None)
            | JoinOperator::Join(JoinConstraint::None)
            | JoinOperator::Inner(JoinConstraint::None)
            | JoinOperator::StraightJoin(JoinConstraint::None) => {
                (JoinType::Cross, true_expr(), Vec::new(), false)
            }
            JoinOperator::CrossJoin(JoinConstraint::On(expr)) => {
                (JoinType::Inner, lower_expr(expr, ctx)?, Vec::new(), false)
            }
            // `NATURAL JOIN`: common columns are resolved against the catalog
            // when planning (the parser has no schema).
            JoinOperator::Join(JoinConstraint::Natural)
            | JoinOperator::Inner(JoinConstraint::Natural)
            | JoinOperator::StraightJoin(JoinConstraint::Natural) => {
                (JoinType::Inner, true_expr(), Vec::new(), true)
            }
            JoinOperator::Left(JoinConstraint::Natural)
            | JoinOperator::LeftOuter(JoinConstraint::Natural) => {
                (JoinType::LeftOuter, true_expr(), Vec::new(), true)
            }
            JoinOperator::Right(JoinConstraint::Natural)
            | JoinOperator::RightOuter(JoinConstraint::Natural) => {
                (JoinType::RightOuter, true_expr(), Vec::new(), true)
            }
            JoinOperator::Join(JoinConstraint::Using(names))
            | JoinOperator::Inner(JoinConstraint::Using(names)) => {
                let cols = using_column_names(names)?;
                let on = using_on_expr_opt(&left_name, &right_name, &cols)?;
                (JoinType::Inner, on, cols, false)
            }
            JoinOperator::Left(JoinConstraint::Using(names))
            | JoinOperator::LeftOuter(JoinConstraint::Using(names)) => {
                let cols = using_column_names(names)?;
                let on = using_on_expr_opt(&left_name, &right_name, &cols)?;
                (JoinType::LeftOuter, on, cols, false)
            }
            JoinOperator::Right(JoinConstraint::Using(names))
            | JoinOperator::RightOuter(JoinConstraint::Using(names)) => {
                let cols = using_column_names(names)?;
                let on = using_on_expr_opt(&left_name, &right_name, &cols)?;
                (JoinType::RightOuter, on, cols, false)
            }
            other => {
                return Err(Error::unsupported(format!(
                    "nested join operator {other:?}"
                )));
            }
        };
        if let crate::ast::FromItem::Table(t) = &right
            && t.lateral
        {
            validate_lateral_join(&tp, &using_cols, natural)?;
        }
        // OrigTblName for ExplainInfo: `t t1` → select.t.a (not select.t1.a).
        let mut alias_map = Vec::new();
        collect_from_item_aliases(&left, &mut alias_map);
        collect_from_item_aliases(&right, &mut alias_map);
        // Keep ON on the SQL aliases: the planner/executor qualify join sides
        // by alias (`t t3` → `t3.a`). Rewriting to the physical name collapses
        // identities when two aliases share one table (`t t3 JOIN t t4`).
        let _ = alias_map;
        left = crate::ast::FromItem::Join {
            left: Box::new(left),
            right: Box::new(right),
            tp,
            on,
            using_cols,
            natural,
        };
    }
    Ok((left, ctes))
}

fn collect_from_item_aliases(item: &crate::ast::FromItem, out: &mut Vec<(String, String)>) {
    match item {
        crate::ast::FromItem::Table(t) => {
            if let Some(physical) = &t.physical {
                out.push((t.name.clone(), physical.clone()));
            }
        }
        crate::ast::FromItem::Join { left, right, .. } => {
            collect_from_item_aliases(left, out);
            collect_from_item_aliases(right, out);
        }
    }
}

/// Lower a SQL table version clause. Only `TIMESTAMP AS OF` emitted by
/// `rewrite_as_of_timestamp` is accepted; it consumes one `pending_as_of_count`
/// slot so user-written version syntax is still a syntax error.
fn take_table_version_as_of(
    version: &Option<sqlparser::ast::TableVersion>,
    ctx: &ParseContext,
) -> Result<Option<String>> {
    match version {
        None => Ok(None),
        Some(sqlparser::ast::TableVersion::TimestampAsOf(expr)) => {
            let remaining = ctx.pending_as_of_count.get();
            if remaining == 0 {
                return Err(Error::new(
                    ERR_PARSE_ERROR,
                    format!("{SYNTAX_ERROR_PREFIX}: unsupported table version clause"),
                ));
            }
            ctx.pending_as_of_count.set(remaining - 1);
            Ok(Some(expr.to_string()))
        }
        Some(_) => Err(Error::new(
            ERR_PARSE_ERROR,
            format!("{SYNTAX_ERROR_PREFIX}: unsupported table version clause"),
        )),
    }
}

fn table_factor_item(
    factor: &TableFactor,
    ctx: &ParseContext,
) -> Result<(crate::ast::FromItem, Vec<CommonTableExpression>)> {
    match factor {
        TableFactor::NestedJoin {
            table_with_joins,
            alias,
        } => {
            if alias.is_some() {
                return Err(Error::unsupported("nested join alias"));
            }
            lower_table_with_joins_item(table_with_joins, ctx)
        }
        TableFactor::Table {
            name,
            alias,
            index_hints,
            partitions,
            version,
            ..
        } => {
            let mut physical = object_table_name(name)?;
            physical.partition_names = partitions.iter().map(|p| p.value.clone()).collect();
            physical.as_of_ts = take_table_version_as_of(version, ctx)?;
            for hint in index_hints {
                if matches!(
                    hint.hint_type,
                    sqlparser::ast::TableIndexHintType::Use
                        | sqlparser::ast::TableIndexHintType::Force
                ) {
                    physical
                        .use_indexes
                        .extend(hint.index_names.iter().map(|n| n.value.clone()));
                }
            }
            // TiDB EXPLAIN uses the table alias as the scan name (`table:t1`).
            if let Some(a) = alias {
                physical.physical = Some(physical.name.clone());
                physical.name = a.name.value.clone();
            }
            Ok((crate::ast::FromItem::Table(physical), Vec::new()))
        }
        other => {
            let (table, _alias, ctes) = table_factor(other, ctx)?;
            Ok((crate::ast::FromItem::Table(table), ctes))
        }
    }
}

fn flatten_from_item_joins(item: &crate::ast::FromItem) -> Vec<Join> {
    /// Return (operand tables in left-to-right order, left-deep join chain).
    /// A right-nested `t1 JOIN (t2 JOIN t3)` must re-associate to the
    /// left-deep chain `[t1 JOIN t2, JOIN t3]` so `restore_view_join` and the
    /// planner iterate the tables in FROM order.
    fn walk(item: &crate::ast::FromItem) -> (Vec<TableName>, Vec<Join>) {
        match item {
            crate::ast::FromItem::Table(t) => (vec![t.clone()], Vec::new()),
            crate::ast::FromItem::Join {
                left,
                right,
                tp,
                on,
                using_cols,
                natural,
            } => {
                let (mut tables, mut joins) = walk(left);
                let (right_tables, right_joins) = walk(right);
                if let (Some(l), Some(r)) = (tables.last().cloned(), right_tables.first().cloned())
                {
                    joins.push(Join {
                        left: l,
                        right: r,
                        tp: *tp,
                        on: on.clone(),
                        using_cols: using_cols.clone(),
                        natural: *natural,
                        straight: false,
                    });
                }
                tables.extend(right_tables);
                joins.extend(right_joins);
                (tables, joins)
            }
        }
    }
    walk(item).1
}

/// Lower `t` or `t1 JOIN t2 ON ... JOIN t3 ON ...` into a left-deep `Join` list.
fn lower_table_with_joins(
    table: &TableWithJoins,
    ctx: &ParseContext,
) -> Result<(TableName, Vec<Join>, Vec<CommonTableExpression>)> {
    let (left, left_alias, mut ctes) = table_factor(&table.relation, ctx)?;
    if table.joins.is_empty() {
        return Ok((left, Vec::new(), ctes));
    }
    let mut out = Vec::new();
    let mut prev = left.clone();
    let mut prev_alias = left_alias;
    for join in &table.joins {
        let (right, right_alias, right_ctes) = table_factor(&join.relation, ctx)?;
        ctes.extend(right_ctes);
        let (tp, on, using_cols, straight, natural) = match &join.join_operator {
            JoinOperator::Join(JoinConstraint::On(expr))
            | JoinOperator::Inner(JoinConstraint::On(expr)) => (
                JoinType::Inner,
                lower_expr(expr, ctx)?,
                Vec::new(),
                false,
                false,
            ),
            JoinOperator::StraightJoin(JoinConstraint::On(expr)) => (
                JoinType::Inner,
                lower_expr(expr, ctx)?,
                Vec::new(),
                true,
                false,
            ),
            JoinOperator::Left(JoinConstraint::On(expr))
            | JoinOperator::LeftOuter(JoinConstraint::On(expr)) => (
                JoinType::LeftOuter,
                lower_expr(expr, ctx)?,
                Vec::new(),
                false,
                false,
            ),
            JoinOperator::Right(JoinConstraint::On(expr))
            | JoinOperator::RightOuter(JoinConstraint::On(expr)) => (
                JoinType::RightOuter,
                lower_expr(expr, ctx)?,
                Vec::new(),
                false,
                false,
            ),
            // MySQL `JOIN` / `INNER JOIN` without ON/USING ≡ CROSS JOIN.
            JoinOperator::CrossJoin(JoinConstraint::None)
            | JoinOperator::Join(JoinConstraint::None)
            | JoinOperator::Inner(JoinConstraint::None) => {
                (JoinType::Cross, true_expr(), Vec::new(), false, false)
            }
            JoinOperator::StraightJoin(JoinConstraint::None) => {
                (JoinType::Cross, true_expr(), Vec::new(), true, false)
            }
            JoinOperator::CrossJoin(JoinConstraint::On(expr)) => (
                JoinType::Inner,
                lower_expr(expr, ctx)?,
                Vec::new(),
                false,
                false,
            ),
            JoinOperator::Semi(JoinConstraint::On(expr))
            | JoinOperator::LeftSemi(JoinConstraint::On(expr)) => (
                JoinType::Semi,
                lower_expr(expr, ctx)?,
                Vec::new(),
                false,
                false,
            ),
            JoinOperator::Anti(JoinConstraint::On(expr))
            | JoinOperator::LeftAnti(JoinConstraint::On(expr)) => (
                JoinType::Anti,
                lower_expr(expr, ctx)?,
                Vec::new(),
                false,
                false,
            ),
            // `NATURAL JOIN`: common columns are resolved against the catalog
            // when planning (the parser has no schema).
            JoinOperator::Join(JoinConstraint::Natural)
            | JoinOperator::Inner(JoinConstraint::Natural)
            | JoinOperator::StraightJoin(JoinConstraint::Natural) => {
                (JoinType::Inner, true_expr(), Vec::new(), false, true)
            }
            JoinOperator::Left(JoinConstraint::Natural)
            | JoinOperator::LeftOuter(JoinConstraint::Natural) => {
                (JoinType::LeftOuter, true_expr(), Vec::new(), false, true)
            }
            JoinOperator::Right(JoinConstraint::Natural)
            | JoinOperator::RightOuter(JoinConstraint::Natural) => {
                (JoinType::RightOuter, true_expr(), Vec::new(), false, true)
            }
            JoinOperator::Join(JoinConstraint::Using(names))
            | JoinOperator::Inner(JoinConstraint::Using(names)) => {
                let cols = using_column_names(names)?;
                let on = using_on_expr(&prev, &right, &cols)?;
                (JoinType::Inner, on, cols, false, false)
            }
            JoinOperator::StraightJoin(JoinConstraint::Using(names)) => {
                let cols = using_column_names(names)?;
                let on = using_on_expr(&prev, &right, &cols)?;
                (JoinType::Inner, on, cols, true, false)
            }
            JoinOperator::Left(JoinConstraint::Using(names))
            | JoinOperator::LeftOuter(JoinConstraint::Using(names)) => {
                let cols = using_column_names(names)?;
                let on = using_on_expr(&prev, &right, &cols)?;
                (JoinType::LeftOuter, on, cols, false, false)
            }
            JoinOperator::Right(JoinConstraint::Using(names))
            | JoinOperator::RightOuter(JoinConstraint::Using(names)) => {
                let cols = using_column_names(names)?;
                let on = using_on_expr(&prev, &right, &cols)?;
                (JoinType::RightOuter, on, cols, false, false)
            }
            // Completeness wave: right semi/anti / full outer.
            other => return Err(Error::unsupported(format!("JOIN {other:?}"))),
        };
        if right.lateral {
            validate_lateral_join(&tp, &using_cols, natural)?;
        }
        let mut alias_map = Vec::new();
        if let Some(alias) = &prev_alias {
            alias_map.push((alias.clone(), prev.name.clone()));
        }
        if let Some(alias) = &right_alias {
            alias_map.push((alias.clone(), right.name.clone()));
        }
        let on = if alias_map.is_empty() {
            on
        } else {
            rewrite_join_on_aliases(on, &alias_map)
        };
        out.push(Join {
            left: prev,
            right: right.clone(),
            tp,
            on,
            using_cols,
            natural,
            straight,
        });
        prev = right;
        prev_alias = right_alias;
    }
    Ok((left, out, ctes))
}

fn show_filter_like_pattern(filter: Option<&ShowStatementFilter>) -> Option<String> {
    match filter {
        Some(ShowStatementFilter::Like(p)) | Some(ShowStatementFilter::ILike(p)) => Some(p.clone()),
        _ => None,
    }
}

fn show_like_pattern(opts: &ShowStatementOptions) -> Option<String> {
    match &opts.filter_position {
        Some(
            ShowStatementFilterPosition::Infix(ShowStatementFilter::Like(p))
            | ShowStatementFilterPosition::Suffix(ShowStatementFilter::Like(p))
            | ShowStatementFilterPosition::Infix(ShowStatementFilter::ILike(p))
            | ShowStatementFilterPosition::Suffix(ShowStatementFilter::ILike(p)),
        ) => Some(p.clone()),
        _ => None,
    }
}

/// `SHOW COLUMNS|TABLES … WHERE <cond>`: TiDB's ShowStmt keeps a generic
/// `Where` filter, applied to the produced result rows.
fn show_where_filter(
    opts: &ShowStatementOptions,
    ctx: &ParseContext,
) -> Result<Option<ShowVarFilter>> {
    match &opts.filter_position {
        Some(
            ShowStatementFilterPosition::Infix(ShowStatementFilter::Where(expr))
            | ShowStatementFilterPosition::Suffix(ShowStatementFilter::Where(expr)),
        ) => Ok(Some(ShowVarFilter::Where(Box::new(lower_expr(expr, ctx)?)))),
        _ => Ok(None),
    }
}

fn using_column_names(names: &[ObjectName]) -> Result<Vec<String>> {
    names
        .iter()
        .map(|name| {
            let parts = object_name_parts(name)?;
            if parts.len() != 1 {
                return Err(Error::unsupported(format!("JOIN USING {name}")));
            }
            Ok(parts[0].clone())
        })
        .collect()
}

/// `USING (c1, c2)` → `left.c1 = right.c1 AND left.c2 = right.c2`.
fn using_on_expr(left: &TableName, right: &TableName, cols: &[String]) -> Result<ExprNode> {
    if cols.is_empty() {
        return Err(Error::new(
            ERR_BAD_FIELD,
            "Unknown column '' in 'from clause'",
        ));
    }
    let mut eqs = cols.iter().map(|col| {
        ExprNode::Binary(crate::ast::expressions::BinaryOpExpr {
            op: Op::Eq,
            left: Box::new(ExprNode::Column(crate::ast::expressions::ColumnNameExpr {
                corr_agg_placeholder: false,
                schema: None,
                table: Some(left.name.clone()),
                name: col.clone(),
            })),
            right: Box::new(ExprNode::Column(crate::ast::expressions::ColumnNameExpr {
                corr_agg_placeholder: false,
                schema: None,
                table: Some(right.name.clone()),
                name: col.clone(),
            })),
            single_cnf_item: false,
        })
    });
    let first = eqs.next().expect("non-empty cols");
    Ok(eqs.fold(first, |acc, next| {
        ExprNode::Binary(crate::ast::expressions::BinaryOpExpr {
            op: Op::LogicAnd,
            left: Box::new(acc),
            right: Box::new(next),
            single_cnf_item: false,
        })
    }))
}

/// `USING (…)` for a nested join item: falls back to `TRUE` when a side has no
/// single representative table (name resolution reports ambiguity later).
fn using_on_expr_opt(
    left: &Option<TableName>,
    right: &Option<TableName>,
    cols: &[String],
) -> Result<ExprNode> {
    match (left, right) {
        (Some(left), Some(right)) => using_on_expr(left, right, cols),
        _ => Ok(true_expr()),
    }
}

/// Two-table DML only: reject n-table JOIN chains on UPDATE / DELETE.
/// Derived sides arrive as synthetic CTEs (named by alias) for the caller to
/// attach to the statement's `WITH`.
fn lower_dml_table(
    table: &TableWithJoins,
    ctx: &ParseContext,
) -> Result<(TableName, Option<Join>, Vec<CommonTableExpression>)> {
    let (name, mut joins, ctes) = lower_table_with_joins(table, ctx)?;
    match joins.len() {
        0 => Ok((name, None, ctes)),
        1 => {
            let join = joins.pop().expect("len == 1");
            if join.tp.is_semi_anti() {
                return Err(Error::unsupported("SEMI/ANTI JOIN in UPDATE/DELETE"));
            }
            Ok((name, Some(join), ctes))
        }
        _ => Err(Error::unsupported("more than two tables in JOIN")),
    }
}

fn check_duplicate_field_names(names: &[String]) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for name in names {
        let key = name.to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        if !seen.insert(key) {
            return Err(Error::new(
                ERR_DUP_FIELDNAME,
                format!("Duplicate column name '{name}'"),
            ));
        }
    }
    Ok(())
}

fn derived_select_names(query: &SelectStmt) -> Result<Vec<String>> {
    let mut names = Vec::with_capacity(query.fields.len());
    for field in &query.fields {
        if let Some(as_name) = &field.as_name
            && !as_name.is_empty()
        {
            names.push(as_name.clone());
            continue;
        }
        // `SELECT *` is lowered as Value(Bytes("*")); uniqueness checked after
        // schema expansion (second --error 1060 case in select.test).
        if matches!(&field.expr, ExprNode::Value(v) if matches!(&v.datum, Datum::Bytes(b) if b == b"*"))
        {
            names.push(String::new());
            continue;
        }
        names.push(match &field.expr {
            ExprNode::Column(col) => col.name.clone(),
            ExprNode::Value(v) => match &v.datum {
                Datum::I64(n) => n.to_string(),
                Datum::U64(n) => n.to_string(),
                Datum::F64(n) => n.to_string(),
                Datum::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
                Datum::Null => "NULL".to_string(),
                other => format!("{other:?}"),
            },
            other => other.restore_string(),
        });
    }
    Ok(names)
}

/// Translate a sqlparser `TABLESAMPLE` clause: the bridge rewrites
/// `TABLESAMPLE REGIONS()` to the internal `ROW(0 ROWS)` marker and every
/// other form to `ROW(1 ROWS)`, so only the marker is accepted.
fn lower_table_sample(sample: &Option<sqlparser::ast::TableSampleKind>) -> Result<bool> {
    let Some(kind) = sample else {
        return Ok(false);
    };
    let ts = match kind {
        sqlparser::ast::TableSampleKind::BeforeTableAlias(ts)
        | sqlparser::ast::TableSampleKind::AfterTableAlias(ts) => ts.as_ref(),
    };
    let regions = matches!(ts.name, Some(sqlparser::ast::TableSampleMethod::Row))
        && ts.quantity.as_ref().is_some_and(|q| {
            matches!(
                &q.value,
                sqlparser::ast::Expr::Value(v)
                    if matches!(&v.value, sqlparser::ast::Value::Number(n, _) if n == "0")
            )
        })
        && ts.seed.is_none()
        && ts.bucket.is_none()
        && ts.offset.is_none();
    if regions {
        Ok(true)
    } else {
        Err(Error::new(
            8128,
            "Invalid TABLESAMPLE: Only supports REGIONS sampling method",
        ))
    }
}

/// Resolve a FROM item. Returns `(physical_name, alias_for_on, ctes)`.
/// Derived tables flatten to synthetic CTEs named by alias.
fn table_factor(
    factor: &TableFactor,
    ctx: &ParseContext,
) -> Result<(TableName, Option<String>, Vec<CommonTableExpression>)> {
    match factor {
        TableFactor::Table {
            name,
            alias,
            index_hints,
            partitions,
            sample,
            version,
            ..
        } => {
            let mut physical = object_table_name(name)?;
            physical.tablesample_regions = lower_table_sample(sample)?;
            physical.partition_names = partitions.iter().map(|p| p.value.clone()).collect();
            physical.as_of_ts = take_table_version_as_of(version, ctx)?;
            // TiDB USE/FORCE INDEX — drive access_path selection in the planner.
            for hint in index_hints {
                if matches!(
                    hint.hint_type,
                    sqlparser::ast::TableIndexHintType::Use
                        | sqlparser::ast::TableIndexHintType::Force
                ) {
                    physical.use_index_hint = true;
                    physical
                        .use_indexes
                        .extend(hint.index_names.iter().map(|n| n.value.clone()));
                } else if hint.hint_type == sqlparser::ast::TableIndexHintType::Ignore {
                    physical.ignore_index_hint = true;
                    physical
                        .ignore_indexes
                        .extend(hint.index_names.iter().map(|n| n.value.clone()));
                }
            }
            // TiDB EXPLAIN uses the table alias as the scan name (`table:t1`).
            let alias = alias.as_ref().map(|a| a.name.value.clone());
            if let Some(a) = &alias {
                physical.physical = Some(physical.name.clone());
                physical.name = a.clone();
            }
            Ok((physical, alias, Vec::new()))
        }
        TableFactor::Derived {
            lateral,
            subquery,
            alias,
            sample,
        } => {
            if sample.is_some() {
                let _ = lower_table_sample(sample)?;
                return Err(Error::new(
                    8128,
                    "Invalid TABLESAMPLE: Only supports REGIONS sampling method",
                ));
            }
            let oracle = ctx.oracle_mode.get();
            let alias_name = alias.as_ref().map(|a| a.name.value.clone());
            let name = match alias_name {
                Some(a) if !a.trim().is_empty() => {
                    let dup = oracle && {
                        let key = a.to_ascii_lowercase();
                        ctx.oracle_dup_derived.borrow().iter().any(|d| d == &key)
                    };
                    if dup {
                        let key = a.to_ascii_lowercase();
                        let index = {
                            let mut map = ctx.oracle_dup_counter.borrow_mut();
                            let entry = map.entry(key).or_insert(0);
                            *entry += 1;
                            *entry
                        };
                        format!("{}__sealdb_dup_{}", a, index)
                    } else {
                        a
                    }
                }
                _ if oracle || ctx.allow_derived_without_alias.get() => {
                    // Oracle mode allows alias-less derived tables; `CREATE
                    // BINDING` parses its original SQL before semantic alias
                    // checks, so give the derived table a private name.
                    static NEXT: std::sync::atomic::AtomicUsize =
                        std::sync::atomic::AtomicUsize::new(0);
                    format!(
                        "__sealdb_derived_{}",
                        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    )
                }
                _ => {
                    return Err(Error::new(
                        1248,
                        "Every derived table must have its own alias",
                    ));
                }
            };
            let col_name_list: Vec<String> = alias
                .as_ref()
                .map(|a| a.columns.iter().map(|col| col.name.value.clone()).collect())
                .unwrap_or_default();
            // Derived may be SELECT or UNION ALL — flatten into CTE seed + set_rest.
            let (mut query, set_rest) = match subquery.body.as_ref() {
                SetExpr::SetOperation { .. } => flatten_set_expr(subquery.body.as_ref(), ctx)?,
                _ => {
                    let q = lower_query(subquery, ctx)?;
                    (q, Vec::new())
                }
            };
            let mut ctes = query.with.take().map(|with| with.ctes).unwrap_or_default();
            if ctes.iter().any(|cte| cte.name.eq_ignore_ascii_case(&name)) {
                return Err(Error::unsupported("duplicate CTE name"));
            }
            // TiDB/MySQL: derived table column names must be unique (errno 1060).
            let names = if col_name_list.is_empty() {
                derived_select_names(&query)?
            } else {
                col_name_list.clone()
            };
            check_duplicate_field_names(&names)?;
            ctes.push(CommonTableExpression {
                name: name.clone(),
                query: Box::new(query),
                col_name_list,
                recursive: None,
                recursive_rest: Vec::new(),
                set_rest,
                // Derived tables merge into the parent plan (TiDB default).
                materialize: CteMaterialize::NotMaterialized,
                limit: None,
                offset: None,
                derived: true,
                from_view: false,
            });
            // CTE physical name is the alias; ON refs already use that name.
            let mut table = TableName::new(None, name);
            table.lateral = *lateral;
            Ok((table, None, ctes))
        }
        // `FROM (t1 JOIN t2 …)` after sqlparser NestedJoin (parens not stripped).
        TableFactor::NestedJoin {
            table_with_joins,
            alias,
        } => {
            if alias.is_some() {
                return Err(Error::unsupported("nested join alias"));
            }
            let (left, joins, ctes) = lower_table_with_joins(table_with_joins, ctx)?;
            if !joins.is_empty() {
                // Fold into a derived CTE so callers that only take one TableName
                // still see a cross/inner product. Prefer rewrite_mysql_paren_from.
                return Err(Error::unsupported(
                    "nested join with multiple tables (use paren-from rewrite)",
                ));
            }
            if !ctes.is_empty() {
                return Err(Error::unsupported("nested derived join"));
            }
            Ok((left, None, ctes))
        }
        other => Err(Error::unsupported(format!("FROM {other}"))),
    }
}

/// Rewrite `alias.col` → `physical.col` so HashJoin key split sees real table names.
fn rewrite_join_on_aliases(expr: ExprNode, aliases: &[(String, String)]) -> ExprNode {
    match expr {
        ExprNode::Column(mut col) => {
            if let Some(table) = col.table.as_deref() {
                for (alias, physical) in aliases {
                    if table.eq_ignore_ascii_case(alias) {
                        col.table = Some(physical.clone());
                        break;
                    }
                }
            }
            ExprNode::Column(col)
        }
        ExprNode::Binary(mut b) => {
            b.left = Box::new(rewrite_join_on_aliases(*b.left, aliases));
            b.right = Box::new(rewrite_join_on_aliases(*b.right, aliases));
            ExprNode::Binary(b)
        }
        ExprNode::Unary(mut u) => {
            u.expr = Box::new(rewrite_join_on_aliases(*u.expr, aliases));
            ExprNode::Unary(u)
        }
        other => other,
    }
}

/// Lower `GROUP BY`, returning the group expressions and whether `WITH ROLLUP`
/// was requested. `CUBE` / `TOTALS` remain unsupported.
fn lower_group_by(group_by: &GroupByExpr, ctx: &ParseContext) -> Result<(Vec<ExprNode>, bool)> {
    match group_by {
        GroupByExpr::Expressions(exprs, modifiers) => {
            let mut rollup = false;
            for modifier in modifiers {
                match modifier {
                    sqlparser::ast::GroupByWithModifier::Rollup => rollup = true,
                    other => {
                        return Err(Error::unsupported(format!("GROUP BY WITH {other}")));
                    }
                }
            }
            let exprs = exprs
                .iter()
                .map(|x| lower_expr(x, ctx))
                .collect::<Result<Vec<_>>>()?;
            Ok((exprs, rollup))
        }
        GroupByExpr::All(_) => Err(Error::unsupported("GROUP BY ALL")),
    }
}

fn lower_order_by(
    order_by: Option<&sqlparser::ast::OrderBy>,
    ctx: &ParseContext,
) -> Result<Vec<ByItem>> {
    let Some(order_by) = order_by else {
        return Ok(Vec::new());
    };
    match &order_by.kind {
        OrderByKind::Expressions(items) => items
            .iter()
            .map(|item| {
                Ok(ByItem {
                    expr: lower_expr(&item.expr, ctx)?,
                    desc: matches!(item.options.sort, Some(OrderBySort::Desc)),
                    reorder: false,
                })
            })
            .collect(),
        other => Err(Error::unsupported(format!("ORDER BY {other:?}"))),
    }
}

fn lower_limit(limit: Option<&LimitClause>) -> Result<(Option<u64>, Option<u64>)> {
    match limit {
        None => Ok((None, None)),
        Some(LimitClause::LimitOffset { limit, offset, .. }) => {
            let limit = limit.as_ref().map(expr_as_u64).transpose()?;
            let offset = offset.as_ref().map(|o| expr_as_u64(&o.value)).transpose()?;
            Ok((limit, offset))
        }
        Some(LimitClause::OffsetCommaLimit { offset, limit }) => {
            Ok((Some(expr_as_u64(limit)?), Some(expr_as_u64(offset)?)))
        }
    }
}

fn expr_as_u64(expr: &Expr) -> Result<u64> {
    match expr {
        Expr::Value(v) => match &v.value {
            Value::Number(n, _) => n
                .parse::<u64>()
                .map_err(|e| Error::new(ERR_PARSE_ERROR, e.to_string())),
            other => Err(Error::unsupported(format!("limit literal {other}"))),
        },
        other => Err(Error::unsupported(format!("limit expression {other}"))),
    }
}

/// Lower `SET col = expr` lists shared by UPDATE and INSERT ... ON DUPLICATE KEY.
fn lower_assignments(
    list: &[sqlparser::ast::Assignment],
    ctx: &ParseContext,
) -> Result<Vec<Assignment>> {
    list.iter()
        .map(|item| {
            let (table, column) = match &item.target {
                AssignmentTarget::ColumnName(name) => assignment_column(name)?,
                AssignmentTarget::Tuple(_) => {
                    return Err(Error::unsupported("tuple UPDATE assignment"));
                }
            };
            Ok(Assignment {
                table,
                column,
                expr: lower_expr(&item.value, ctx)?,
            })
        })
        .collect()
}

/// Lower UPDATE, including two-table JOIN. FROM / RETURNING are not in TiDB v8.5.8.
fn lower_update(update: &Update, ctx: &ParseContext) -> Result<Statement> {
    // two-table UPDATE JOIN. TiDB v8.5.8 has no UPDATE FROM / RETURNING.
    if update.from.is_some() || update.returning.is_some() || update.output.is_some() {
        return Err(Error::unsupported("UPDATE FROM / RETURNING"));
    }
    let (table, join, additional_joins, join_conds, mut derived_tables, derived_ctes) =
        lower_update_tables(&update.table, ctx)?;
    derived_tables.extend(std::mem::take(
        &mut *ctx.derived_update_aliases.borrow_mut(),
    ));
    let with = merge_with_ctes(None, derived_ctes)?;
    let order_by = lower_order_by_exprs(&update.order_by, ctx)?;
    let limit = update.limit.as_ref().map(expr_as_u64).transpose()?;
    if join.is_some() && (!order_by.is_empty() || limit.is_some()) {
        return Err(Error::unsupported("ORDER BY / LIMIT on multi-table UPDATE"));
    }
    let list = lower_assignments(&update.assignments, ctx)?;
    if list.is_empty() {
        return Err(Error::unsupported("UPDATE without SET"));
    }
    let mut selection = update
        .selection
        .as_ref()
        .map(|x| lower_expr(x, ctx))
        .transpose()?;
    for cond in join_conds {
        selection = Some(match selection {
            Some(prev) => ExprNode::Binary(crate::ast::expressions::BinaryOpExpr {
                op: crate::opcode::Op::LogicAnd,
                left: Box::new(prev),
                right: Box::new(cond),
                single_cnf_item: false,
            }),
            None => cond,
        });
    }
    let ignore = has_dml_ignore_hint(&update.optimizer_hints);
    Ok(Statement::Update(UpdateStmt {
        text: update.to_string(),
        ignore,
        table,
        join,
        additional_joins,
        derived_tables,
        list,
        selection,
        order_by,
        limit,
        with,
        check_option_where: None,
        check_option_view: None,
    }))
}

/// First table, its join, remaining joins, join conditions and CTE list of an
/// UPDATE target.
type UpdateTables = (
    TableName,
    Option<Join>,
    Vec<Join>,
    Vec<ExprNode>,
    Vec<String>,
    Vec<CommonTableExpression>,
);

/// Lower the UPDATE target list, accepting `t1, t2, t3` / `t1 JOIN t2 JOIN t3`
/// chains. Returns the first table, its join (if any), the remaining joins and
/// the join conditions that do not fit on the first join.
fn lower_update_tables(table: &TableWithJoins, ctx: &ParseContext) -> Result<UpdateTables> {
    fn collect(
        item: &crate::ast::FromItem,
        names: &mut Vec<TableName>,
        edges: &mut Vec<(JoinType, ExprNode, bool)>,
    ) -> Result<()> {
        match item {
            crate::ast::FromItem::Table(t) => {
                names.push(t.clone());
                Ok(())
            }
            crate::ast::FromItem::Join {
                left,
                right,
                tp,
                on,
                using_cols: _,
                natural,
            } => {
                collect(left, names, edges)?;
                match right.as_ref() {
                    crate::ast::FromItem::Table(t) => names.push(t.clone()),
                    crate::ast::FromItem::Join { .. } => {
                        return Err(Error::unsupported("nested join in UPDATE"));
                    }
                }
                edges.push((*tp, on.clone(), *natural));
                Ok(())
            }
        }
    }
    let (item, ctes) = lower_table_with_joins_item(table, ctx)?;
    // Derived sides stay readable but are not updatable targets (TiDB 1288).
    let derived: Vec<String> = ctes.iter().map(|cte| cte.name.clone()).collect();
    let derived_ctes = ctes;
    let mut names = Vec::new();
    let mut edges = Vec::new();
    collect(&item, &mut names, &mut edges)?;
    let Some(first) = names.first().cloned() else {
        return Err(Error::unsupported("UPDATE without table"));
    };
    if names.len() < 2 {
        return Ok((first, None, Vec::new(), Vec::new(), derived, derived_ctes));
    }
    let head_right = names[1].clone();
    let (head_tp, head_on, head_natural) =
        edges
            .first()
            .cloned()
            .unwrap_or((JoinType::Inner, true_expr(), false));
    let head = Join {
        left: first.clone(),
        right: head_right.clone(),
        tp: head_tp,
        on: head_on,
        using_cols: Vec::new(),
        natural: head_natural,
        straight: false,
    };
    let mut additional = Vec::new();
    let mut prev = head_right;
    for (i, (tp, on, natural)) in edges.into_iter().enumerate().skip(1) {
        let right = names[i + 1].clone();
        additional.push(Join {
            left: prev.clone(),
            right: right.clone(),
            tp,
            on,
            using_cols: Vec::new(),
            natural,
            straight: false,
        });
        prev = right;
    }
    Ok((
        first,
        Some(head),
        additional,
        Vec::new(),
        derived,
        derived_ctes,
    ))
}
/// Flatten a right-nested `t1 JOIN (t2 JOIN t3)` chain (sqlparser's shape for
/// three or more tables) into a left-deep list. Only comma-style inner joins
/// with conditions in `WHERE` are accepted; `ON`/`USING` need re-association.
fn lower_delete_join_chain(
    table: &TableWithJoins,
    ctx: &ParseContext,
) -> Result<(TableName, Option<Join>, Vec<Join>)> {
    fn collect(item: &crate::ast::FromItem, out: &mut Vec<TableName>) -> Result<()> {
        match item {
            crate::ast::FromItem::Table(t) => {
                out.push(t.clone());
                Ok(())
            }
            crate::ast::FromItem::Join {
                left,
                right,
                tp,
                on,
                using_cols,
                natural,
            } => {
                let is_true = is_true_placeholder(on);
                if !is_true
                    || !using_cols.is_empty()
                    || *natural
                    || !matches!(tp, JoinType::Inner | JoinType::Cross)
                {
                    return Err(Error::unsupported("nested join with ON in DELETE"));
                }
                collect(left, out)?;
                collect(right, out)?;
                Ok(())
            }
        }
    }
    let (item, _ctes) = lower_table_with_joins_item(table, ctx)?;
    let mut names = Vec::new();
    collect(&item, &mut names)?;
    let Some(first) = names.first().cloned() else {
        return Err(Error::unsupported("DELETE without table"));
    };
    let mut joins = Vec::new();
    let mut prev = first.clone();
    for right in names.into_iter().skip(1) {
        joins.push(Join {
            left: prev.clone(),
            right: right.clone(),
            tp: JoinType::Inner,
            on: true_expr(),
            using_cols: Vec::new(),
            natural: false,
            straight: false,
        });
        prev = right;
    }
    let head = joins.first().cloned();
    let extra = joins.into_iter().skip(1).collect();
    Ok((first, head, extra))
}

/// Lower DELETE, including `DELETE t1 FROM t1 JOIN t2` and `USING`. RETURNING stays rejected.
fn lower_delete(delete: &Delete, ctx: &ParseContext) -> Result<Statement> {
    // two-table DELETE. TiDB v8.5.8 has no DELETE RETURNING.
    if delete.returning.is_some() || delete.output.is_some() {
        return Err(Error::unsupported("DELETE RETURNING"));
    }
    let from = match &delete.from {
        FromTable::WithFromKeyword(tables) | FromTable::WithoutKeyword(tables) => tables,
    };
    let (target, tables, derived_ctes) = if let Some(using) = &delete.using {
        if using.len() != 1 {
            return Err(Error::unsupported("comma joins"));
        }
        let (rel_table, rel_join, ctes) = lower_dml_table(&using[0], ctx)?;
        let tables = if !delete.tables.is_empty() {
            delete
                .tables
                .iter()
                .map(object_table_name)
                .collect::<Result<Vec<_>>>()?
        } else {
            from.iter()
                .map(|twj| {
                    if !twj.joins.is_empty() {
                        return Err(Error::unsupported("JOIN in DELETE FROM list"));
                    }
                    let (name, _alias, ctes) = table_factor(&twj.relation, ctx)?;
                    if !ctes.is_empty() {
                        return Err(Error::unsupported("derived table in UPDATE/DELETE"));
                    }
                    Ok(name)
                })
                .collect::<Result<Vec<_>>>()?
        };
        ((rel_table, rel_join, Vec::new()), tables, ctes)
    } else if from.len() == 2 && ctx.allow_derived_without_alias.get() {
        // Binding grammar (`CREATE BINDING ... DELETE t1 FROM t1, t2`) parses
        // the comma list; ordinary statements keep reporting it unsupported.
        let (left, left_join, left_ctes) = lower_dml_table(&from[0], ctx)?;
        let (right, right_join, right_ctes) = lower_dml_table(&from[1], ctx)?;
        let mut ctes = left_ctes;
        ctes.extend(right_ctes);
        if left_join.is_some() || right_join.is_some() {
            return Err(Error::unsupported("JOIN in DELETE FROM list"));
        }
        let join = Join {
            left: left.clone(),
            right,
            tp: JoinType::Cross,
            on: true_expr(),
            using_cols: Vec::new(),
            natural: false,
            straight: false,
        };
        let tables = delete
            .tables
            .iter()
            .map(object_table_name)
            .collect::<Result<Vec<_>>>()?;
        ((left, Some(join), Vec::new()), tables, ctes)
    } else if from.len() > 1 && !delete.tables.is_empty() {
        // `DELETE t1 FROM t1, t2 WHERE ...`: MySQL's comma-separated
        // multi-table form. Each FROM factor must be a plain table (a JOIN
        // inside a factor is handled by the single-factor branch).
        let mut factors = Vec::with_capacity(from.len());
        for twj in from.iter() {
            if !twj.joins.is_empty() {
                return Err(Error::unsupported("JOIN in DELETE FROM list"));
            }
            let (name, _alias, ctes) = table_factor(&twj.relation, ctx)?;
            if !ctes.is_empty() {
                return Err(Error::unsupported("derived table in UPDATE/DELETE"));
            }
            factors.push(name);
        }
        let first = factors[0].clone();
        let mut joins: Vec<Join> = Vec::new();
        let mut prev = first.clone();
        for right in factors.into_iter().skip(1) {
            joins.push(Join {
                left: prev.clone(),
                right: right.clone(),
                tp: JoinType::Inner,
                on: true_expr(),
                using_cols: Vec::new(),
                natural: false,
                straight: false,
            });
            prev = right;
        }
        let head = joins.first().cloned();
        let extra = joins.into_iter().skip(1).collect();
        let tables = delete
            .tables
            .iter()
            .map(object_table_name)
            .collect::<Result<Vec<_>>>()?;
        ((first, head, extra), tables, Vec::new())
    } else {
        if from.len() != 1 {
            return Err(Error::unsupported("multi-table DELETE"));
        }
        let (rel_table, rel_join, extra, ctes) = match lower_dml_table(&from[0], ctx) {
            Ok((table, join, ctes)) => (table, join, Vec::new(), ctes),
            Err(e) if e.message.contains("nested join") => {
                let (table, join, extra) = lower_delete_join_chain(&from[0], ctx)?;
                (table, join, extra, Vec::new())
            }
            Err(e) => return Err(e),
        };
        let tables = delete
            .tables
            .iter()
            .map(object_table_name)
            .collect::<Result<Vec<_>>>()?;
        ((rel_table, rel_join, extra), tables, ctes)
    };
    let (table, join, additional_joins) = target;
    let order_by = lower_order_by_exprs(&delete.order_by, ctx)?;
    let limit = delete.limit.as_ref().map(expr_as_u64).transpose()?;
    if join.is_some() && (!order_by.is_empty() || limit.is_some()) {
        return Err(Error::unsupported("ORDER BY / LIMIT on multi-table DELETE"));
    }
    if join.is_some() && tables.is_empty() {
        return Err(Error::unsupported("multi-table DELETE without table list"));
    }
    let ignore = has_dml_ignore_hint(&delete.optimizer_hints);
    let with = merge_with_ctes(None, derived_ctes)?;
    Ok(Statement::Delete(DeleteStmt {
        text: delete.to_string(),
        ignore,
        table,
        tables,
        join,
        additional_joins,
        selection: delete
            .selection
            .as_ref()
            .map(|x| lower_expr(x, ctx))
            .transpose()?,
        order_by,
        limit,
        with,
    }))
}

/// Marker optimizer hint that survives sqlparser for MySQL `UPDATE/DELETE IGNORE`.
const DML_IGNORE_HINT: &str = "SEALDB_DML_IGNORE";

fn has_dml_ignore_hint(hints: &[sqlparser::ast::OptimizerHint]) -> bool {
    hints
        .iter()
        .any(|h| h.text.trim().eq_ignore_ascii_case(DML_IGNORE_HINT))
}

/// MySQL `DELETE t1.*, t2.* FROM …`: sqlparser's delete target list only
/// accepts table names, so drop the `.*` wildcard (the target is the table).
fn rewrite_delete_star_targets(sql: &str) -> String {
    let chunks = split_top_level_statements(sql);
    let mut out = String::with_capacity(sql.len());
    for (i, chunk) in chunks.iter().enumerate() {
        if i > 0 {
            out.push(';');
        }
        out.push_str(&rewrite_one_delete_star_targets(chunk));
    }
    out
}

fn rewrite_one_delete_star_targets(chunk: &str) -> String {
    let Some((kw, rest)) = take_leading_word(chunk) else {
        return chunk.to_string();
    };
    if !kw.eq_ignore_ascii_case("DELETE") {
        return chunk.to_string();
    }
    let Some(from_pos) = top_level_word_position(rest, "FROM") else {
        return chunk.to_string();
    };
    let head = &rest[..from_pos];
    if !head.contains(".*") {
        return chunk.to_string();
    }
    let mut stripped = String::with_capacity(head.len());
    let mut chars = head.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if ch == '.' && head[idx + 1..].starts_with('*') {
            chars.next();
            continue;
        }
        stripped.push(ch);
    }
    format!("{kw}{stripped}{}", &rest[from_pos..])
}

/// Byte offset of `word` at paren depth 0 outside quotes/comments.
fn top_level_word_position(text: &str, word: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' | b'`' => quote = Some(b),
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i += 2;
                continue;
            }
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {
                if depth == 0
                    && bytes.len() - i >= word.len()
                    && bytes[i..i + word.len()].eq_ignore_ascii_case(word.as_bytes())
                    && (i == 0 || !is_word_byte(bytes[i - 1]))
                    && bytes.get(i + word.len()).is_none_or(|b| !is_word_byte(*b))
                {
                    return Some(i);
                }
            }
        }
        i += 1;
    }
    None
}

/// sqlparser's MySQL dialect has no `UPDATE IGNORE` / `DELETE IGNORE`; rewrite
/// the keyword into an optimizer hint the lowering step recovers.
fn rewrite_dml_ignore(sql: &str) -> String {
    let chunks = split_top_level_statements(sql);
    let mut out = String::with_capacity(sql.len() + 32);
    for (i, chunk) in chunks.iter().enumerate() {
        if i > 0 {
            out.push(';');
        }
        out.push_str(&rewrite_one_dml_ignore(chunk));
    }
    out
}

fn rewrite_one_dml_ignore(chunk: &str) -> String {
    let Some((kw, rest)) = take_leading_word(chunk) else {
        return chunk.to_string();
    };
    let kw_upper = kw.to_ascii_uppercase();
    if kw_upper != "UPDATE" && kw_upper != "DELETE" {
        return chunk.to_string();
    }
    let Some((word, after)) = take_leading_word(rest) else {
        return chunk.to_string();
    };
    if !word.eq_ignore_ascii_case("IGNORE") {
        return chunk.to_string();
    }
    let mut out = String::with_capacity(chunk.len() + 24);
    out.push_str(kw);
    out.push_str(rest.split_at(word_start_offset(rest)).0);
    out.push_str(&format!("/*+ {DML_IGNORE_HINT} */ "));
    out.push_str(after);
    out
}

/// Byte offset where the first word of `text` starts (skips whitespace/comments).
fn word_start_offset(text: &str) -> usize {
    text.len() - text.trim_start_matches(is_sql_space).len()
}

fn is_sql_space(c: char) -> bool {
    c.is_whitespace()
}

/// Split into statements on `;` outside quotes and comments.
/// MySQL `SET @v := expr` (assignment operator) — sqlparser's SET grammar
/// only accepts `=` / `TO`, so rewrite `:=` to `=` inside SET statements.
/// `:=` in any other statement stays for the expression lowering.
fn rewrite_set_assign_operator(sql: &str) -> String {
    if !sql.contains(":=") {
        return sql.to_string();
    }
    let stmts = split_top_level_statements(sql);
    let mut out = String::with_capacity(sql.len());
    for (idx, stmt) in stmts.iter().enumerate() {
        if idx > 0 {
            out.push(';');
        }
        if statement_is_set(stmt) {
            out.push_str(&replace_assign_operator(stmt));
        } else {
            out.push_str(stmt);
        }
    }
    out
}

/// sqlparser has no grammar for `SET CHARACTER SET <charset>`; capture it into
/// a dedicated statement and leave a `SET NAMES` placeholder for parsing.
fn at_statement_start_skipping_comments(bytes: &[u8], target: usize) -> bool {
    let mut start = 0;
    let mut i = 0;
    while i < target {
        if let Some(next) = skip_comment_or_literal(bytes, i) {
            i = next;
            continue;
        }
        if bytes[i] == b';' {
            start = i + 1;
        }
        i += 1;
    }
    let mut j = start;
    while j < target {
        if let Some(next) = skip_comment_or_literal(bytes, j) {
            j = next;
            continue;
        }
        if !bytes[j].is_ascii_whitespace() {
            return false;
        }
        j += 1;
    }
    j == target
}

/// Skip whitespace and SQL comments (including `#` line comments).
fn skip_sql_blanks(bytes: &[u8], mut i: usize) -> usize {
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) == Some(&b'#') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes.get(i) == Some(&b'-') && bytes.get(i + 1) == Some(&b'-') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes.get(i) == Some(&b'/') && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        return i;
    }
}

fn parse_set_character_set(bytes: &[u8], set_end: usize) -> Option<(Statement, usize)> {
    let after = skip_sql_blanks(bytes, set_end);
    if !keyword_at(bytes, after, "CHARACTER") {
        return None;
    }
    let after = skip_sql_blanks(bytes, after + "CHARACTER".len());
    if !keyword_at(bytes, after, "SET") {
        return None;
    }
    let i = skip_sql_blanks(bytes, after + "SET".len());
    // Charset operand: quoted literal or bare identifier.
    let (value, end) = match bytes.get(i) {
        Some(&quote @ (b'\'' | b'"')) => {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j] != quote {
                j += 1;
            }
            (
                String::from_utf8_lossy(&bytes[i + 1..j.min(bytes.len())]).into_owned(),
                (j + 1).min(bytes.len()),
            )
        }
        Some(_) => {
            let mut j = i;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_' || bytes[j] == b'-')
            {
                j += 1;
            }
            if j == i {
                return None;
            }
            (String::from_utf8_lossy(&bytes[i..j]).into_owned(), j)
        }
        None => return None,
    };
    Some((
        Statement::SetCharacterSet(SetCharacterSetStmt { charset: value }),
        end,
    ))
}

/// Whether the statement text (comments / whitespace skipped) starts with SET.
fn statement_is_set(stmt: &str) -> bool {
    let bytes = stmt.as_bytes();
    let mut i = 0;
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) == Some(&b'-') && bytes.get(i + 1) == Some(&b'-') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes.get(i) == Some(&b'/') && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        break;
    }
    let rest = &stmt[i..];
    let word: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    word.eq_ignore_ascii_case("set")
}

/// Replace `:=` with `=` outside quoted strings / comments.
fn replace_assign_operator(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            quote @ (b'\'' | b'"' | b'`') => {
                out.push(quote as char);
                i += 1;
                while i < bytes.len() {
                    let ch = bytes[i];
                    out.push(ch as char);
                    if ch == b'\\' && quote != b'`' && i + 1 < bytes.len() {
                        out.push(bytes[i + 1] as char);
                        i += 2;
                        continue;
                    }
                    i += 1;
                    if ch == quote {
                        if i < bytes.len() && bytes[i] == quote {
                            out.push(quote as char);
                            i += 1;
                            continue;
                        }
                        break;
                    }
                }
            }
            b':' if bytes.get(i + 1) == Some(&b'=') => {
                out.push('=');
                i += 2;
            }
            other => {
                out.push(other as char);
                i += 1;
            }
        }
    }
    out
}

fn split_top_level_statements(sql: &str) -> Vec<&str> {
    let bytes = sql.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' | b'`' => {
                let quote = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' && quote != b'`' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == quote {
                        if i + 1 < bytes.len() && bytes[i + 1] == quote {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            b';' => {
                out.push(&sql[start..i]);
                start = i + 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    out.push(&sql[start..]);
    out
}

/// Leading word (skipping whitespace) plus the remaining text after it.
fn take_leading_word(text: &str) -> Option<(&str, &str)> {
    let trimmed = text.trim_start();
    let end = trimmed
        .char_indices()
        .find(|(_, c)| !(c.is_alphanumeric() || *c == '_'))
        .map(|(i, _)| i)
        .unwrap_or(trimmed.len());
    if end == 0 {
        return None;
    }
    Some((&trimmed[..end], &trimmed[end..]))
}

/// Split `col` / `t.col` / `db.t.col` into `(table, column)` for UPDATE SET.
fn assignment_column(name: &ObjectName) -> Result<(Option<String>, String)> {
    let parts = object_name_parts(name)?;
    match parts.as_slice() {
        [column] => Ok((None, column.clone())),
        [table, column] => Ok((Some(table.clone()), column.clone())),
        [schema, table, column] => Ok((Some(format!("{schema}.{table}")), column.clone())),
        _ => Err(Error::unsupported(format!("UPDATE column {name}"))),
    }
}

fn lower_truncate(truncate: &sqlparser::ast::Truncate) -> Result<Statement> {
    let target = truncate
        .table_names
        .first()
        .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "missing table name"))?;
    if truncate.table_names.len() != 1 {
        return Err(Error::unsupported("TRUNCATE multiple tables"));
    }
    if truncate.partitions.is_some() {
        return Err(Error::unsupported("TRUNCATE PARTITION"));
    }
    Ok(Statement::TruncateTable(TruncateTableStmt {
        table: object_table_name(&target.name)?,
    }))
}

/// Extract MySQL `LOAD DATA [LOCAL] INFILE ... INTO TABLE`.
fn extract_load_data(sql: &str) -> Result<(String, Vec<Option<Statement>>)> {
    let bytes = sql.as_bytes();
    let mut out = String::new();
    let mut ops = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if keyword_at(bytes, i, "LOAD") {
            let after_load = skip_ws(bytes, i + "LOAD".len());
            if keyword_at(bytes, after_load, "DATA") {
                let mut j = skip_ws(bytes, after_load + "DATA".len());
                let local = if keyword_at(bytes, j, "LOCAL") {
                    j = skip_ws(bytes, j + "LOCAL".len());
                    true
                } else {
                    false
                };
                if !keyword_at(bytes, j, "INFILE") {
                    i = push_sql_char(&mut out, sql, i);
                    continue;
                }
                j = skip_ws(bytes, j + "INFILE".len());
                let (path, after_path) = read_sql_string(bytes, j)?;
                j = skip_ws(bytes, after_path);
                if keyword_at(bytes, j, "REPLACE") || keyword_at(bytes, j, "IGNORE") {
                    // MVB: accept and ignore REPLACE/IGNORE keyword before INTO.
                    let kw = if keyword_at(bytes, j, "REPLACE") {
                        "REPLACE".len()
                    } else {
                        "IGNORE".len()
                    };
                    j = skip_ws(bytes, j + kw);
                }
                if !keyword_at(bytes, j, "INTO") {
                    return Err(Error::new(ERR_PARSE_ERROR, "LOAD DATA missing INTO TABLE"));
                }
                j = skip_ws(bytes, j + "INTO".len());
                if !keyword_at(bytes, j, "TABLE") {
                    return Err(Error::new(ERR_PARSE_ERROR, "LOAD DATA missing INTO TABLE"));
                }
                j = skip_ws(bytes, j + "TABLE".len());
                let (schema, name, after_name) = read_qualified_name(bytes, j)?;
                j = skip_ws(bytes, after_name);
                let mut fields_terminated_by = "\t".to_string();
                let mut lines_terminated_by = "\n".to_string();
                let mut ignore_lines = 0u64;
                let mut columns = Vec::new();
                loop {
                    j = skip_ws(bytes, j);
                    if j >= bytes.len() || bytes[j] == b';' {
                        break;
                    }
                    if keyword_at(bytes, j, "FIELDS") || keyword_at(bytes, j, "COLUMNS") {
                        let kw = if keyword_at(bytes, j, "FIELDS") {
                            "FIELDS".len()
                        } else {
                            "COLUMNS".len()
                        };
                        j = skip_ws(bytes, j + kw);
                        if keyword_at(bytes, j, "TERMINATED") {
                            j = skip_ws(bytes, j + "TERMINATED".len());
                            if !keyword_at(bytes, j, "BY") {
                                return Err(Error::new(
                                    ERR_PARSE_ERROR,
                                    "LOAD DATA FIELDS TERMINATED BY",
                                ));
                            }
                            j = skip_ws(bytes, j + "BY".len());
                            let (term, next) = read_sql_string(bytes, j)?;
                            fields_terminated_by = unescape_sql_string(&term);
                            j = next;
                            continue;
                        }
                        return Err(Error::unsupported("LOAD DATA FIELDS option"));
                    }
                    if keyword_at(bytes, j, "LINES") {
                        j = skip_ws(bytes, j + "LINES".len());
                        if keyword_at(bytes, j, "TERMINATED") {
                            j = skip_ws(bytes, j + "TERMINATED".len());
                            if !keyword_at(bytes, j, "BY") {
                                return Err(Error::new(
                                    ERR_PARSE_ERROR,
                                    "LOAD DATA LINES TERMINATED BY",
                                ));
                            }
                            j = skip_ws(bytes, j + "BY".len());
                            let (term, next) = read_sql_string(bytes, j)?;
                            lines_terminated_by = unescape_sql_string(&term);
                            j = next;
                            continue;
                        }
                        return Err(Error::unsupported("LOAD DATA LINES option"));
                    }
                    if keyword_at(bytes, j, "IGNORE") {
                        j = skip_ws(bytes, j + "IGNORE".len());
                        let (n, next) = read_signed_number(bytes, j)?;
                        if n < 0 {
                            return Err(Error::new(ERR_PARSE_ERROR, "IGNORE lines must be >= 0"));
                        }
                        ignore_lines = n as u64;
                        j = skip_ws(bytes, next);
                        if keyword_at(bytes, j, "LINES") || keyword_at(bytes, j, "ROWS") {
                            let kw = if keyword_at(bytes, j, "LINES") {
                                "LINES".len()
                            } else {
                                "ROWS".len()
                            };
                            j = skip_ws(bytes, j + kw);
                        }
                        continue;
                    }
                    if bytes[j] == b'(' {
                        j += 1;
                        loop {
                            j = skip_ws(bytes, j);
                            if j < bytes.len() && bytes[j] == b')' {
                                j += 1;
                                break;
                            }
                            let (col, next) = read_ident(bytes, j);
                            if col.is_empty() {
                                return Err(Error::new(ERR_PARSE_ERROR, "LOAD DATA column list"));
                            }
                            columns.push(col);
                            j = skip_ws(bytes, next);
                            if j < bytes.len() && bytes[j] == b',' {
                                j += 1;
                                continue;
                            }
                            if j < bytes.len() && bytes[j] == b')' {
                                j += 1;
                                break;
                            }
                            return Err(Error::new(ERR_PARSE_ERROR, "LOAD DATA column list"));
                        }
                        continue;
                    }
                    break;
                }
                out.push_str("SET NAMES '__sealdb_load__'");
                ops.push(Some(Statement::LoadData(LoadDataStmt {
                    local,
                    path,
                    table: TableName::new(schema, name),
                    fields_terminated_by,
                    lines_terminated_by,
                    ignore_lines,
                    columns,
                })));
                i = j;
                continue;
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    Ok((out, ops))
}

fn read_sql_string(bytes: &[u8], start: usize) -> Result<(String, usize)> {
    let i = skip_ws(bytes, start);
    if i >= bytes.len() || (bytes[i] != b'\'' && bytes[i] != b'"') {
        return Err(Error::new(ERR_PARSE_ERROR, "expected string literal"));
    }
    let quote = bytes[i];
    let mut j = i + 1;
    let mut out = String::new();
    while j < bytes.len() {
        if bytes[j] == quote {
            if j + 1 < bytes.len() && bytes[j + 1] == quote {
                out.push(char::from(quote));
                j += 2;
                continue;
            }
            return Ok((out, j + 1));
        }
        if bytes[j] == b'\\' && j + 1 < bytes.len() {
            j += 1;
            match bytes[j] {
                b'n' => out.push('\n'),
                b't' => out.push('\t'),
                b'r' => out.push('\r'),
                b'0' => out.push('\0'),
                other => out.push(char::from(other)),
            }
            j += 1;
            continue;
        }
        let rest = std::str::from_utf8(&bytes[j..])
            .map_err(|_| Error::new(ERR_PARSE_ERROR, "invalid UTF-8 in string literal"))?;
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        j += ch.len_utf8();
    }
    Err(Error::new(ERR_PARSE_ERROR, "unterminated string literal"))
}

fn unescape_sql_string(s: &str) -> String {
    // Already unescaped by read_sql_string; keep for TERMINATED BY values.
    s.to_string()
}

/// Extract CREATE/DROP/ALTER SEQUENCE (sqlparser MySQL coverage is incomplete).
fn extract_sequence_ddl(sql: &str) -> Result<(String, Vec<Option<Statement>>)> {
    let bytes = sql.as_bytes();
    let mut out = String::new();
    let mut ops = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        // `SHOW CREATE SEQUENCE <name>` must not be mistaken for a CREATE
        // SEQUENCE statement. It resolves the permanent sequence namespace
        // (temporary tables never shadow it).
        if keyword_at(bytes, i, "SHOW") {
            let after_show = skip_ws(bytes, i + "SHOW".len());
            if keyword_at(bytes, after_show, "CREATE") {
                let after_create = skip_ws(bytes, after_show + "CREATE".len());
                if keyword_at(bytes, after_create, "SEQUENCE") {
                    let after_seq = skip_ws(bytes, after_create + "SEQUENCE".len());
                    let (schema, name, end) = read_qualified_name(bytes, after_seq)?;
                    out.push_str("SET NAMES '__sealdb_seq__'");
                    ops.push(Some(Statement::Show(ShowStmt {
                        kind: ShowStmtKind::CreateSequence,
                        db_name: None,
                        table: Some(TableName::new(schema, name)),
                        user: None,
                        using_roles: Vec::new(),
                        full: false,
                        pattern: None,
                        column: None,
                        var_scope: ShowVarScope::Session,
                        filter: None,
                    })));
                    i = end;
                    continue;
                }
            }
        }
        if keyword_at(bytes, i, "CREATE") {
            let after_create = skip_ws(bytes, i + "CREATE".len());
            if keyword_at(bytes, after_create, "SEQUENCE") {
                let mut j = skip_ws(bytes, after_create + "SEQUENCE".len());
                let if_not_exists = if keyword_at(bytes, j, "IF") {
                    let after_if = skip_ws(bytes, j + "IF".len());
                    if keyword_at(bytes, after_if, "NOT") {
                        let after_not = skip_ws(bytes, after_if + "NOT".len());
                        if keyword_at(bytes, after_not, "EXISTS") {
                            j = skip_ws(bytes, after_not + "EXISTS".len());
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };
                let (schema, name, after_name) = read_qualified_name(bytes, j)?;
                j = skip_ws(bytes, after_name);
                let (options, end) = parse_sequence_option_tail(bytes, j, true)?;
                out.push_str("SET NAMES '__sealdb_seq__'");
                ops.push(Some(Statement::CreateSequence(CreateSequenceStmt {
                    if_not_exists,
                    name: TableName::new(schema, name),
                    options,
                })));
                i = end;
                continue;
            }
        }
        if keyword_at(bytes, i, "DROP") {
            let after_drop = skip_ws(bytes, i + "DROP".len());
            if keyword_at(bytes, after_drop, "SEQUENCE") {
                let mut j = skip_ws(bytes, after_drop + "SEQUENCE".len());
                let if_exists = if keyword_at(bytes, j, "IF") {
                    let after_if = skip_ws(bytes, j + "IF".len());
                    if keyword_at(bytes, after_if, "EXISTS") {
                        j = skip_ws(bytes, after_if + "EXISTS".len());
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                let mut sequences = Vec::new();
                loop {
                    let (schema, name, next) = read_qualified_name(bytes, j)?;
                    sequences.push(TableName::new(schema, name));
                    j = skip_ws(bytes, next);
                    if j < bytes.len() && bytes[j] == b',' {
                        j = skip_ws(bytes, j + 1);
                        continue;
                    }
                    break;
                }
                out.push_str("SET NAMES '__sealdb_seq__'");
                ops.push(Some(Statement::DropSequence(DropSequenceStmt {
                    if_exists,
                    sequences,
                })));
                i = j;
                continue;
            }
        }
        if keyword_at(bytes, i, "ALTER") {
            let after_alter = skip_ws(bytes, i + "ALTER".len());
            if keyword_at(bytes, after_alter, "SEQUENCE") {
                let mut j = skip_ws(bytes, after_alter + "SEQUENCE".len());
                let if_exists = if keyword_at(bytes, j, "IF") {
                    let after_if = skip_ws(bytes, j + "IF".len());
                    if keyword_at(bytes, after_if, "EXISTS") {
                        j = skip_ws(bytes, after_if + "EXISTS".len());
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                let (schema, name, after_name) = read_qualified_name(bytes, j)?;
                j = skip_ws(bytes, after_name);
                let (options, end) = parse_sequence_option_tail(bytes, j, false)?;
                out.push_str("SET NAMES '__sealdb_seq__'");
                ops.push(Some(Statement::AlterSequence(AlterSequenceStmt {
                    if_exists,
                    name: TableName::new(schema, name),
                    options,
                })));
                i = end;
                continue;
            }
        }
        i = push_sql_char(&mut out, sql, i);
    }
    Ok((out, ops))
}

fn read_qualified_name(bytes: &[u8], start: usize) -> Result<(Option<String>, String, usize)> {
    let (first, after_first) = read_ident(bytes, start);
    if first.is_empty() {
        return Err(Error::new(ERR_PARSE_ERROR, "missing sequence name"));
    }
    let after_first = skip_ws(bytes, after_first);
    if after_first < bytes.len() && bytes[after_first] == b'.' {
        let (second, after_second) = read_ident(bytes, skip_ws(bytes, after_first + 1));
        if second.is_empty() {
            return Err(Error::new(ERR_PARSE_ERROR, "missing sequence name"));
        }
        Ok((Some(first), second, after_second))
    } else {
        Ok((None, first, after_first))
    }
}

fn parse_sequence_option_tail(
    bytes: &[u8],
    mut i: usize,
    allow_table_options: bool,
) -> Result<(SequenceOptionSet, usize)> {
    let mut options = SequenceOptionSet::default();
    loop {
        i = skip_ws(bytes, i);
        if i >= bytes.len() || bytes[i] == b';' {
            break;
        }
        if keyword_at(bytes, i, "INCREMENT") {
            let mut j = skip_ws(bytes, i + "INCREMENT".len());
            if keyword_at(bytes, j, "BY") {
                j = skip_ws(bytes, j + "BY".len());
            }
            j = skip_sequence_eq(bytes, j);
            let (num, next) = read_signed_number(bytes, j)?;
            options.increment = Some(num);
            i = next;
            continue;
        }
        if keyword_at(bytes, i, "MINVALUE") {
            let j = skip_sequence_eq(bytes, skip_ws(bytes, i + "MINVALUE".len()));
            let (num, next) = read_signed_number(bytes, j)?;
            options.min_value = Some(num);
            i = next;
            continue;
        }
        if keyword_at(bytes, i, "MAXVALUE") {
            let j = skip_sequence_eq(bytes, skip_ws(bytes, i + "MAXVALUE".len()));
            let (num, next) = read_signed_number(bytes, j)?;
            options.max_value = Some(num);
            i = next;
            continue;
        }
        if keyword_at(bytes, i, "START") {
            let mut j = skip_ws(bytes, i + "START".len());
            if keyword_at(bytes, j, "WITH") {
                j = skip_ws(bytes, j + "WITH".len());
            }
            j = skip_sequence_eq(bytes, j);
            let (num, next) = read_signed_number(bytes, j)?;
            options.start = Some(num);
            i = next;
            continue;
        }
        if keyword_at(bytes, i, "CACHE") {
            let j = skip_sequence_eq(bytes, skip_ws(bytes, i + "CACHE".len()));
            let (num, next) = read_signed_number(bytes, j)?;
            options.cache = Some(num);
            i = next;
            continue;
        }
        if keyword_at(bytes, i, "COMMENT") {
            let mut j = skip_ws(bytes, i + "COMMENT".len());
            j = skip_sequence_eq(bytes, j);
            let (text, next) = read_sequence_string(bytes, j)?;
            options.comment = Some(text);
            i = next;
            continue;
        }
        if keyword_at(bytes, i, "NOCACHE") || keyword_at(bytes, i, "NO") {
            if keyword_at(bytes, i, "NOCACHE") {
                options.no_cache = true;
                i = skip_ws(bytes, i + "NOCACHE".len());
                continue;
            }
            let after_no = skip_ws(bytes, i + "NO".len());
            if keyword_at(bytes, after_no, "MINVALUE") {
                options.no_min = true;
                i = skip_ws(bytes, after_no + "MINVALUE".len());
                continue;
            }
            if keyword_at(bytes, after_no, "MAXVALUE") {
                options.no_max = true;
                i = skip_ws(bytes, after_no + "MAXVALUE".len());
                continue;
            }
            if keyword_at(bytes, after_no, "CACHE") {
                options.no_cache = true;
                i = skip_ws(bytes, after_no + "CACHE".len());
                continue;
            }
            if keyword_at(bytes, after_no, "CYCLE") {
                options.cycle = Some(false);
                i = skip_ws(bytes, after_no + "CYCLE".len());
                continue;
            }
        }
        if keyword_at(bytes, i, "CYCLE") {
            options.cycle = Some(true);
            i = skip_ws(bytes, i + "CYCLE".len());
            continue;
        }
        if keyword_at(bytes, i, "NOCYCLE") {
            options.cycle = Some(false);
            i = skip_ws(bytes, i + "NOCYCLE".len());
            continue;
        }
        if keyword_at(bytes, i, "RESTART") {
            let mut j = skip_ws(bytes, i + "RESTART".len());
            options.restart = true;
            if keyword_at(bytes, j, "WITH") {
                j = skip_ws(bytes, j + "WITH".len());
                let (num, next) = read_signed_number(bytes, j)?;
                options.start = Some(num);
                i = next;
            } else {
                // RESTART alone goes back to the sequence's stored START WITH.
                options.start = None;
                i = j;
            }
            continue;
        }
        break;
    }
    if allow_table_options && let Some(end) = skip_sequence_table_option_tail(bytes, i) {
        // TiDB's `CREATE SEQUENCE` grammar ends with
        // `CreateTableOptionListOpt` and the DDL layer ignores those options
        // (e.g. `ENGINE=InnoDB`).
        i = end;
    }
    Ok((options, i))
}

/// Lenient scanner for the optional `CREATE TABLE`-style option list TiDB
/// accepts after `CREATE SEQUENCE` options (`ENGINE=InnoDB`,
/// `DEFAULT CHARSET=utf8mb4`, ...). Returns the end offset only when the rest
/// of the statement is exactly such a list; otherwise `None` so the caller
/// leaves the text for sqlparser to reject.
fn skip_sequence_table_option_tail(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    let mut consumed = false;
    loop {
        i = skip_ws(bytes, i);
        if i >= bytes.len() || bytes[i] == b';' {
            return consumed.then_some(i);
        }
        let (key, mut j) = read_ident(bytes, i);
        if key.is_empty() {
            return None;
        }
        j = skip_ws(bytes, j);
        // `DEFAULT CHARSET=…` / `DEFAULT COLLATE=…`.
        if key.eq_ignore_ascii_case("DEFAULT") {
            consumed = true;
            i = j;
            continue;
        }
        if j < bytes.len() && bytes[j] == b'=' {
            j = skip_ws(bytes, j + 1);
        }
        if j < bytes.len() && (bytes[j] == b'\'' || bytes[j] == b'"') {
            let (_, next) = read_sql_string(bytes, j).ok()?;
            j = next;
        } else if j < bytes.len() && bytes[j] == b'(' {
            j = skip_balanced_parens(bytes, j)?;
        } else if j < bytes.len()
            && (bytes[j].is_ascii_digit()
                || bytes[j] == b'-'
                || bytes[j] == b'+'
                || bytes[j] == b'.')
            && let Ok((_, next)) = read_signed_number(bytes, j)
        {
            j = next;
        } else {
            let (value, mut next) = read_ident(bytes, j);
            if !value.is_empty() {
                loop {
                    let k = skip_ws(bytes, next);
                    if k < bytes.len() && bytes[k] == b'.' {
                        let (part, after) = read_ident(bytes, skip_ws(bytes, k + 1));
                        if part.is_empty() {
                            return None;
                        }
                        next = after;
                    } else {
                        break;
                    }
                }
            }
            j = next;
        }
        consumed = true;
        i = j;
    }
}

fn skip_balanced_parens(bytes: &[u8], start: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            b'\'' | b'"' => {
                let (_, next) = read_sql_string(bytes, i).ok()?;
                i = next;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Sequence options accept an optional `=` between the keyword and its
/// value (`INCREMENT = 2`, `COMMENT = 'x'`), as TiDB's grammar does.
fn skip_sequence_eq(bytes: &[u8], i: usize) -> usize {
    let j = skip_ws(bytes, i);
    if j < bytes.len() && bytes[j] == b'=' {
        skip_ws(bytes, j + 1)
    } else {
        j
    }
}

fn read_sequence_string(bytes: &[u8], start: usize) -> Result<(String, usize)> {
    let i = skip_ws(bytes, start);
    if i < bytes.len() && bytes[i] == b'_' {
        // `_utf8mb4'…'` charset introducer.
        let mut j = i + 1;
        while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
            j += 1;
        }
        return read_sql_string(bytes, j);
    }
    read_sql_string(bytes, i)
}

fn read_signed_number(bytes: &[u8], start: usize) -> Result<(i64, usize)> {
    let mut i = skip_ws(bytes, start);
    let neg = if i < bytes.len() && bytes[i] == b'-' {
        i += 1;
        true
    } else if i < bytes.len() && bytes[i] == b'+' {
        i += 1;
        false
    } else {
        false
    };
    if i >= bytes.len() || !bytes[i].is_ascii_digit() {
        return Err(Error::new(ERR_PARSE_ERROR, "expected sequence number"));
    }
    let mut j = i;
    while j < bytes.len() && bytes[j].is_ascii_digit() {
        j += 1;
    }
    let raw = std::str::from_utf8(&bytes[i..j])
        .map_err(|_| Error::new(ERR_PARSE_ERROR, "invalid sequence number"))?;
    let mut value: i64 = raw
        .parse()
        .map_err(|_| Error::new(ERR_PARSE_ERROR, format!("invalid sequence number {raw}")))?;
    if neg {
        value = -value;
    }
    Ok((value, j))
}

fn lower_create_view(create: &CreateView, ctx: &ParseContext) -> Result<Statement> {
    if create.materialized {
        return Err(Error::unsupported("CREATE MATERIALIZED VIEW"));
    }
    if create.temporary {
        return Err(Error::unsupported("CREATE TEMPORARY VIEW"));
    }
    if create.if_not_exists {
        return Err(Error::unsupported("CREATE VIEW IF NOT EXISTS"));
    }
    let view_query = unparenthesized_query(&create.query);
    let (select, select_set) = match view_query.body.as_ref() {
        SetExpr::SetOperation { .. } => {
            let mut set = lower_set_opr(view_query, ctx)?;
            set.with = lower_with(view_query.with.as_ref(), ctx)?;
            // `lower_set_opr` keeps each arm's own source text, so the first
            // arm's optimizer hints survive (`ViewInfo.select_stmt` is
            // rendered from the AST by the DDL).
            let first = set.first.clone();
            (first, Some(Box::new(set)))
        }
        _ => {
            // `lower_query` keeps the source text (with its `/*+ … */` query
            // block hints): the planner and the persisted view definition both
            // read hints from it.
            let select = lower_query(view_query, ctx)?;
            (select, None)
        }
    };
    let (algorithm, definer, security) = match &create.params {
        Some(params) => {
            let algorithm = params
                .algorithm
                .as_ref()
                .map(|a| match a {
                    CreateViewAlgorithm::Undefined => "UNDEFINED",
                    CreateViewAlgorithm::Merge => "MERGE",
                    CreateViewAlgorithm::TempTable => "TEMPTABLE",
                })
                .unwrap_or("UNDEFINED")
                .to_string();
            let definer = params
                .definer
                .as_ref()
                .map(|d| match d {
                    GranteeName::UserHost { user, host } => {
                        format!("`{}`@`{}`", user.value, host.value)
                    }
                    GranteeName::ObjectName(name) => name.to_string(),
                })
                .unwrap_or_else(|| "CURRENT_USER".to_string());
            let security = params
                .security
                .as_ref()
                .map(|s| match s {
                    CreateViewSecurity::Definer => "DEFINER",
                    CreateViewSecurity::Invoker => "INVOKER",
                })
                .unwrap_or("DEFINER")
                .to_string();
            (algorithm, definer, security)
        }
        None => (
            "UNDEFINED".to_string(),
            "CURRENT_USER".to_string(),
            "DEFINER".to_string(),
        ),
    };
    Ok(Statement::CreateView(CreateViewStmt {
        or_replace: create.or_replace,
        view_name: object_table_name(&create.name)?,
        cols: create
            .columns
            .iter()
            .map(|col| col.name.value.clone())
            .collect(),
        select: Box::new(select),
        select_set,
        algorithm,
        definer,
        security,
        check_option: "NONE".to_string(),
    }))
}

/// Temporal function defaults stay literal (`DEFAULT now(2)` →
/// `DEFAULT CURRENT_TIMESTAMP(2)`), so they are never expression defaults.
fn is_temporal_default_fn(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "now"
            | "current_timestamp"
            | "localtime"
            | "localtimestamp"
            | "curdate"
            | "current_date"
            | "curtime"
            | "current_time"
            | "utc_date"
            | "utc_time"
            | "utc_timestamp"
            | "sysdate"
    )
}

/// Formats TiDB accepts for a `DEFAULT (date_format(now(), …))` expression.
const DEFAULT_DATE_FORMATS: [&str; 4] = [
    "%Y-%m",
    "%Y-%m-%d",
    "%Y-%m-%d %H.%i.%s",
    "%Y-%m-%d %H:%i:%s",
];

fn disallowed_default_func(column: &str, shown: &str) -> Error {
    Error::new(
        3770,
        format!(
            "Default value expression of column '{column}' contains a disallowed function: `{shown}`."
        ),
    )
}

fn default_literal_text(arg: &ExprNode) -> Option<String> {
    match arg {
        ExprNode::Value(ValueExpr {
            datum: Datum::Bytes(bytes),
        }) => Some(String::from_utf8_lossy(bytes).into_owned()),
        ExprNode::Func(f) if f.name.eq_ignore_ascii_case(internal::UTF8MB4_LITERAL) => {
            f.args.first().and_then(default_literal_text)
        }
        _ => None,
    }
}

/// `true` when `node` cannot fold to a constant: a non-deterministic function
/// (`uuid`, `rand`, …) appears somewhere in its argument tree. TiDB only keeps
/// a `REPLACE(...)` expression default while the value stays row-dependent.
fn default_expr_is_nonconstant(node: &ExprNode) -> bool {
    match node {
        ExprNode::Func(f) => {
            let name = f.name.to_ascii_lowercase();
            matches!(name.as_str(), "uuid" | "uuid_short" | "rand")
                || f.args.iter().any(default_expr_is_nonconstant)
        }
        ExprNode::Cast(c) => default_expr_is_nonconstant(&c.expr),
        ExprNode::Unary(u) => default_expr_is_nonconstant(&u.expr),
        ExprNode::Binary(b) => {
            default_expr_is_nonconstant(&b.left) || default_expr_is_nonconstant(&b.right)
        }
        _ => false,
    }
}

/// TiDB `getFuncCallDefaultValue`: only a short list of function shapes may
/// back a `DEFAULT (expr)` default (3770 otherwise).
pub fn validate_default_func_expr(column: &str, node: &ExprNode) -> Result<()> {
    let ExprNode::Func(func) = node else {
        return Ok(());
    };
    let name = func.name.to_ascii_lowercase();
    let args = &func.args;
    match name.as_str() {
        // Temporal spellings are literal defaults (`CURRENT_TIMESTAMP`).
        "current_timestamp" | "current_date" | "curdate" | "curtime" | "current_time"
        | "localtime" | "localtimestamp" | "utc_date" | "utc_time" | "utc_timestamp"
        | "sysdate" | "now" => Ok(()),
        "nextval" => Ok(()),
        "rand" | "uuid" | "uuid_to_bin" => Ok(()),
        "date_format" => {
            let now_first = matches!(
                args.first(),
                Some(ExprNode::Func(inner)) if inner.name.eq_ignore_ascii_case("now")
            );
            if now_first && args.len() == 2 {
                if let Some(text) = default_literal_text(&args[1])
                    && DEFAULT_DATE_FORMATS.contains(&text.as_str())
                {
                    return Ok(());
                }
                if let Some(text) = default_literal_text(&args[1]) {
                    return Err(disallowed_default_func(
                        column,
                        &format!("KindString {text}"),
                    ));
                }
            }
            Err(disallowed_default_func(
                column,
                &format!("{} with disallowed args", func.name),
            ))
        }
        "replace" => {
            // TiDB keeps a `REPLACE(...)` default only while its value stays
            // non-constant: the first argument must call a non-deterministic
            // function (directly or under `UPPER`/`CONVERT(... USING ...)`),
            // so a fully constant spelling is rejected (3770).
            if args.len() == 3 && default_expr_is_nonconstant(&args[0]) {
                return Ok(());
            }
            Err(disallowed_default_func(
                column,
                &format!("{} with disallowed args", func.name),
            ))
        }
        "upper" => {
            if args.len() == 1
                && let ExprNode::Func(substring) = &args[0]
                && substring.name.eq_ignore_ascii_case("substring_index")
                && substring.args.len() == 3
                && matches!(
                    substring.args.first(),
                    Some(ExprNode::Func(u)) if u.name.eq_ignore_ascii_case("user")
                )
                && let Some(text) = default_literal_text(&substring.args[1])
            {
                if text == "@" {
                    return Ok(());
                }
                return Err(disallowed_default_func(
                    column,
                    &format!("KindString {text}"),
                ));
            }
            Err(disallowed_default_func(
                column,
                &format!("{} with disallowed args", func.name),
            ))
        }
        "str_to_date" => {
            if args.len() == 2 && args.iter().all(|arg| default_literal_text(arg).is_some()) {
                Ok(())
            } else {
                Err(disallowed_default_func(
                    column,
                    &format!("{} with disallowed args", func.name),
                ))
            }
        }
        "json_object" | "json_array" | "json_quote" | "vec_from_text" => Ok(()),
        _ => Err(disallowed_default_func(column, &func.name)),
    }
}

/// `DEFAULT` value. A bare function call becomes an expression default
/// (`is_expr = true` + TiDB-restored spelling); everything else keeps its
/// literal text.
fn default_value_text(
    column: &str,
    expr: &Expr,
    validate: bool,
    ctx: &ParseContext,
) -> Result<ColumnDefault> {
    default_value_text_inner(column, expr, validate, false, ctx)
}

/// `paren` records that the value came from `DEFAULT (…)`: a parenthesized
/// temporal call is an expression default (`DEFAULT (current_date())` keeps
/// `DefaultIsExpr`), while the bare spelling stays a literal
/// `CURRENT_TIMESTAMP` default.
fn default_value_text_inner(
    column: &str,
    expr: &Expr,
    validate: bool,
    paren: bool,
    ctx: &ParseContext,
) -> Result<ColumnDefault> {
    if let Expr::Nested(inner) = expr {
        return default_value_text_inner(column, inner, validate, true, ctx);
    }
    let Ok(node) = lower_expr(expr, ctx) else {
        return Ok(ColumnDefault {
            text: expr.to_string(),
            is_expr: false,
        });
    };
    if let ExprNode::Func(func) = &node
        && (paren || !is_temporal_default_fn(&func.name))
    {
        // `ALTER TABLE … ADD COLUMN` defers the shape check: TiDB reports the
        // binlog-safety error (1674) before anything validates the function
        // whitelist, so the DDL layer validates the expression default later.
        if validate {
            validate_default_func_expr(column, &node)?;
        }
        return Ok(ColumnDefault {
            text: node.restore_string_generated(),
            is_expr: true,
        });
    }
    Ok(ColumnDefault {
        text: expr.to_string(),
        is_expr: false,
    })
}

fn lower_column_default(
    column: &str,
    options: &[sqlparser::ast::ColumnOptionDef],
    ctx: &ParseContext,
) -> Result<Option<ColumnDefault>> {
    // MySQL keeps the last `DEFAULT` when a column repeats it
    // (`a double DEFAULT 1.0 DEFAULT 2.0` → default 2.0).
    match options.iter().rev().find_map(|opt| match &opt.option {
        sqlparser::ast::ColumnOption::Default(expr) => Some(expr),
        _ => None,
    }) {
        Some(expr) => Ok(Some(default_value_text(column, expr, true, ctx)?)),
        None => Ok(None),
    }
}

/// `ALTER TABLE … ADD COLUMN` default: an expression default is stored without
/// running the shape whitelist (the DDL layer reports 1674 first).
pub(crate) fn lower_add_column_default(
    column: &str,
    options: &[sqlparser::ast::ColumnOptionDef],
    ctx: &ParseContext,
) -> Result<Option<ColumnDefault>> {
    match options.iter().rev().find_map(|opt| match &opt.option {
        sqlparser::ast::ColumnOption::Default(expr) => Some(expr),
        _ => None,
    }) {
        Some(expr) => Ok(Some(default_value_text(column, expr, false, ctx)?)),
        None => Ok(None),
    }
}

/// `DEFAULT <expr>` from an `ALTER TABLE … CHANGE/MODIFY COLUMN` option list
/// (sqlparser stores those as bare `ColumnOption`s).
fn lower_column_option_default(
    column: &str,
    options: &[sqlparser::ast::ColumnOption],
    ctx: &ParseContext,
) -> Result<Option<ColumnDefault>> {
    match options.iter().rev().find_map(|opt| match opt {
        sqlparser::ast::ColumnOption::Default(expr) => Some(expr),
        _ => None,
    }) {
        Some(expr) => Ok(Some(default_value_text(column, expr, true, ctx)?)),
        None => Ok(None),
    }
}

/// Whether a column option comment is one of the parser bridge's marker
/// comments (options rewritten from syntax sqlparser cannot represent).
fn is_column_marker_comment(text: &str) -> bool {
    text.starts_with(AUTO_RANDOM_MARKER_PREFIX)
        || text == CLUSTERED_MARKER
        || text == NONCLUSTERED_MARKER
        || text == GLOBAL_INDEX_MARKER
        || text == ZEROFILL_COMMENT_MARKER
        || text == BINARY_ATTR_COMMENT_MARKER
}

/// `COMMENT '<text>'` of a column definition (marker comments are options
/// rewritten from other syntax, e.g. `AUTO_RANDOM`, and are never the comment).
fn lower_column_comment(options: &[sqlparser::ast::ColumnOptionDef]) -> Option<String> {
    options.iter().find_map(|opt| match &opt.option {
        sqlparser::ast::ColumnOption::Comment(text) if !is_column_marker_comment(text) => {
            Some(text.clone())
        }
        _ => None,
    })
}

/// `COMMENT '<text>'` of an `ALTER TABLE … CHANGE/MODIFY COLUMN` option list.
fn lower_column_option_comment(options: &[sqlparser::ast::ColumnOption]) -> Option<String> {
    options.iter().find_map(|opt| match opt {
        sqlparser::ast::ColumnOption::Comment(text) if !is_column_marker_comment(text) => {
            Some(text.clone())
        }
        _ => None,
    })
}

/// `ZEROFILL` column attribute (rewritten to `UNSIGNED COMMENT <marker>`).
fn lower_column_zerofill(options: &[sqlparser::ast::ColumnOptionDef]) -> bool {
    options.iter().any(|opt| {
        matches!(&opt.option, sqlparser::ast::ColumnOption::Comment(text)
            if text == ZEROFILL_COMMENT_MARKER)
    })
}

/// `ZEROFILL` attribute in an `ALTER TABLE … CHANGE/MODIFY COLUMN` option list.
fn lower_column_option_zerofill(options: &[sqlparser::ast::ColumnOption]) -> bool {
    options.iter().any(|opt| {
        matches!(opt, sqlparser::ast::ColumnOption::Comment(text)
            if text == ZEROFILL_COMMENT_MARKER)
    })
}

/// MySQL `BINARY` column attribute (`VARCHAR(10) BINARY`).
fn lower_column_binary_attr(options: &[sqlparser::ast::ColumnOptionDef]) -> bool {
    options.iter().any(|opt| {
        matches!(&opt.option, sqlparser::ast::ColumnOption::Comment(text)
            if text == BINARY_ATTR_COMMENT_MARKER)
    })
}

/// `BINARY` attribute in an `ALTER TABLE … CHANGE/MODIFY COLUMN` option list.
fn lower_column_option_binary_attr(options: &[sqlparser::ast::ColumnOption]) -> bool {
    options.iter().any(|opt| {
        matches!(opt, sqlparser::ast::ColumnOption::Comment(text)
            if text == BINARY_ATTR_COMMENT_MARKER)
    })
}

/// `CHARACTER SET <name>` in an `ALTER TABLE … CHANGE/MODIFY COLUMN` definition.
fn lower_column_option_charset(options: &[sqlparser::ast::ColumnOption]) -> Option<String> {
    options.iter().find_map(|opt| match opt {
        sqlparser::ast::ColumnOption::CharacterSet(name) => Some(object_name_text(name)),
        _ => None,
    })
}

/// `COLLATE <name>` in an `ALTER TABLE … CHANGE/MODIFY COLUMN` definition.
fn lower_column_option_collate(options: &[sqlparser::ast::ColumnOption]) -> Option<String> {
    options.iter().find_map(|opt| match opt {
        sqlparser::ast::ColumnOption::Collation(name) => Some(object_name_text(name)),
        _ => None,
    })
}

fn lower_generated_column(
    options: &[sqlparser::ast::ColumnOptionDef],
    ctx: &ParseContext,
) -> Result<Option<GeneratedColumn>> {
    for opt in options {
        if let sqlparser::ast::ColumnOption::Generated {
            generation_expr: Some(expr),
            generation_expr_mode,
            ..
        } = &opt.option
        {
            let stored = matches!(
                generation_expr_mode,
                Some(sqlparser::ast::GeneratedExpressionMode::Stored)
            );
            let rendered = lower_expr(expr, ctx)?.restore_string_generated();
            let source = format!("{expr}");
            let expr = replay_generated_charset_introducers(&rendered, &source);
            return Ok(Some(GeneratedColumn { expr, stored }));
        }
    }
    Ok(None)
}

/// `GENERATED ALWAYS AS (expr)` from an `ALTER TABLE … CHANGE/MODIFY COLUMN`
/// option list (sqlparser stores those as bare `ColumnOption`s).
fn lower_column_option_generated(
    options: &[sqlparser::ast::ColumnOption],
    ctx: &ParseContext,
) -> Result<Option<GeneratedColumn>> {
    for opt in options {
        if let sqlparser::ast::ColumnOption::Generated {
            generation_expr: Some(expr),
            generation_expr_mode,
            ..
        } = opt
        {
            let stored = matches!(
                generation_expr_mode,
                Some(sqlparser::ast::GeneratedExpressionMode::Stored)
            );
            let rendered = lower_expr(expr, ctx)?.restore_string_generated();
            let source = format!("{expr}");
            let expr = replay_generated_charset_introducers(&rendered, &source);
            return Ok(Some(GeneratedColumn { expr, stored }));
        }
    }
    Ok(None)
}

/// TiDB `ColumnOptionAutoIncrement`: `AUTO_INCREMENT` arrives from sqlparser
/// as a dialect-specific option token.
/// `NOT NULL` (and `PRIMARY KEY`, which implies it).
fn lower_not_null(options: &[sqlparser::ast::ColumnOptionDef]) -> bool {
    options.iter().any(|opt| {
        matches!(
            opt.option,
            sqlparser::ast::ColumnOption::NotNull | sqlparser::ast::ColumnOption::PrimaryKey(_)
        )
    })
}

/// Column `NOT NULL` / `NULL` option as an explicit tri-state, so CHANGE /
/// MODIFY can tell "unspecified" from "drop the NOT NULL flag".
fn lower_not_null_option(options: &[sqlparser::ast::ColumnOption]) -> Option<bool> {
    if options.iter().any(|opt| {
        matches!(
            opt,
            sqlparser::ast::ColumnOption::NotNull | sqlparser::ast::ColumnOption::PrimaryKey(_)
        )
    }) {
        return Some(true);
    }
    options
        .iter()
        .any(|opt| matches!(opt, sqlparser::ast::ColumnOption::Null))
        .then_some(false)
}

/// Column `ON UPDATE <expr>` (TiDB `ColumnOptionOnUpdate`) kept as SQL text.
fn lower_column_on_update(options: &[sqlparser::ast::ColumnOptionDef]) -> Option<String> {
    options.iter().find_map(|opt| match &opt.option {
        sqlparser::ast::ColumnOption::OnUpdate(expr) => Some(expr.to_string()),
        _ => None,
    })
}

/// Column `CHARACTER SET <name>` option (TiDB `FieldType.Charset`).
fn lower_column_charset(options: &[sqlparser::ast::ColumnOptionDef]) -> Option<String> {
    options.iter().find_map(|opt| match &opt.option {
        sqlparser::ast::ColumnOption::CharacterSet(name) => Some(object_name_text(name)),
        _ => None,
    })
}

/// Column `COLLATE <name>` option (TiDB `FieldType.Collate`).
fn lower_column_collate(options: &[sqlparser::ast::ColumnOptionDef]) -> Option<String> {
    options.iter().find_map(|opt| match &opt.option {
        sqlparser::ast::ColumnOption::Collation(name) => Some(object_name_text(name)),
        _ => None,
    })
}

fn object_name_text(name: &ObjectName) -> String {
    name.to_string().trim_matches('`').to_string()
}

fn lower_auto_increment(options: &[sqlparser::ast::ColumnOptionDef]) -> bool {
    options.iter().any(|opt| match &opt.option {
        sqlparser::ast::ColumnOption::DialectSpecific(tokens) => tokens.iter().any(|t| {
            matches!(t, sqlparser::tokenizer::Token::Word(w) if w.value.eq_ignore_ascii_case("AUTO_INCREMENT"))
        }),
        _ => false,
    })
}

fn lower_create_table(create: &CreateTable, ctx: &ParseContext) -> Result<Statement> {
    // LIKE / AS SELECT. TEMPORARY tables are session-local (handled by the
    // session, not the persisted DDL path).
    let refer_table = match &create.like {
        Some(CreateTableLikeKind::Plain(like) | CreateTableLikeKind::Parenthesized(like)) => {
            if like.defaults.is_some() {
                return Err(Error::unsupported(
                    "CREATE TABLE LIKE INCLUDING/EXCLUDING DEFAULTS",
                ));
            }
            Some(object_table_name(&like.name)?)
        }
        None => None,
    };
    let select = match create.query.as_deref() {
        Some(query) => Some(Box::new(lower_query(query, ctx)?)),
        None => None,
    };
    if refer_table.is_some() && select.is_some() {
        return Err(Error::unsupported("CREATE TABLE LIKE ... AS SELECT"));
    }
    if refer_table.is_some() && (!create.columns.is_empty() || !create.constraints.is_empty()) {
        return Err(Error::unsupported("CREATE TABLE LIKE with column list"));
    }
    let mut cols = Vec::with_capacity(create.columns.len());
    let mut col_primary: Option<String> = None;
    let mut col_pk_clustered = false;
    let mut col_pk_nonclustered = false;
    let mut col_pk_global = false;
    for col in &create.columns {
        cols.push(ColumnDef {
            name: col.name.value.clone(),
            type_name: col.data_type.to_string(),
            default: lower_column_default(&col.name.value, &col.options, ctx)?,
            generated: lower_generated_column(&col.options, ctx)?,
            auto_increment: lower_auto_increment(&col.options),
            auto_random: lower_auto_random(&col.options),
            auto_random_range: lower_auto_random_range(&col.options),
            not_null: lower_not_null(&col.options),
            explicit_null: col
                .options
                .iter()
                .any(|opt| matches!(opt.option, sqlparser::ast::ColumnOption::Null)),
            inline_primary_key: col
                .options
                .iter()
                .any(|opt| matches!(opt.option, sqlparser::ast::ColumnOption::PrimaryKey(_))),
            on_update: lower_column_on_update(&col.options),
            charset: lower_column_charset(&col.options),
            collate: lower_column_collate(&col.options),
            comment: lower_column_comment(&col.options),
            zerofill: lower_column_zerofill(&col.options),
            binary_attr: lower_column_binary_attr(&col.options),
        });
        for opt in &col.options {
            match &opt.option {
                sqlparser::ast::ColumnOption::Comment(comment) if comment == CLUSTERED_MARKER => {
                    col_pk_clustered = true;
                }
                sqlparser::ast::ColumnOption::Comment(comment)
                    if comment == NONCLUSTERED_MARKER =>
                {
                    col_pk_nonclustered = true;
                }
                sqlparser::ast::ColumnOption::Comment(comment)
                    if comment == GLOBAL_INDEX_MARKER =>
                {
                    col_pk_global = true;
                }
                sqlparser::ast::ColumnOption::PrimaryKey(pk)
                    if index_def_global(&pk.index_options) =>
                {
                    if col_primary.is_some() {
                        return Err(Error::unsupported("multiple column PRIMARY KEY"));
                    }
                    col_primary = Some(col.name.value.clone());
                    col_pk_global = true;
                }
                sqlparser::ast::ColumnOption::PrimaryKey(_) => {
                    if col_primary.is_some() {
                        return Err(Error::unsupported("multiple column PRIMARY KEY"));
                    }
                    col_primary = Some(col.name.value.clone());
                }
                _ => {}
            }
        }
    }
    if cols.is_empty() && refer_table.is_none() && select.is_none() {
        // TiDB `buildTableInfo`: a table needs at least one column (1113).
        return Err(Error::new(
            ERR_TABLE_MUST_HAVE_COLUMNS,
            "A table must have at least 1 column",
        ));
    }
    let mut indices = lower_table_indices(&create.constraints, ctx)?;
    // Inline `c int UNIQUE` → unique index named after the column.
    for col in &create.columns {
        if col
            .options
            .iter()
            .any(|opt| {
                matches!(&opt.option, sqlparser::ast::ColumnOption::Unique(u) if u.columns.is_empty())
            })
            && !indices.iter().any(|i| {
                i.columns.len() == 1
                    && i.columns[0]
                        .column_name()
                        .is_some_and(|n| n.eq_ignore_ascii_case(&col.name.value))
            })
        {
            indices.push(IndexDef {
                comment: None,
                name: col.name.value.clone(),
                columns: vec![IndexPart::column(col.name.value.clone())],
                unique: true,
                primary: false,
                global: false,
                nonclustered: false,
                clustered: false,
                invisible: false,
                where_clause: None,
                fulltext: false,
                anonymous: true,
                hypo: false,
            });
        }
    }
    // `a int primary key` → synthetic PRIMARY KEY index (TiDB pk_is_handle).
    if let Some(name) = col_primary
        && !indices.iter().any(|i| i.primary)
    {
        // TiDB allocates the implicit index of an inline `c … PRIMARY KEY`
        // after the table-level constraints when the key is explicitly
        // NONCLUSTERED (`(id date primary key nonclustered, …, key (val))`
        // prints `KEY val` first). A clustered inline key keeps index id 1.
        let index = IndexDef {
            comment: None,
            name: "PRIMARY".into(),
            columns: vec![IndexPart::column(name)],
            unique: true,
            primary: true,
            global: col_pk_global,
            nonclustered: col_pk_nonclustered,
            clustered: col_pk_clustered && !col_pk_nonclustered,
            invisible: false,
            where_clause: None,
            fulltext: false,
            anonymous: false,
            hypo: false,
        };
        if col_pk_nonclustered {
            indices.push(index);
        } else {
            indices.insert(0, index);
        }
    }
    validate_create_table_options(&create.table_options)?;
    let (charset, collate) = lower_table_charset_collate(&create.table_options)?;
    let comment = lower_table_comment(&create.table_options).or_else(|| {
        // `COMMENT [=] 'text'` may land in `CreateTable.comment` instead of the
        // generic option list depending on dialect/grammar.
        create.comment.as_ref().map(|def| match def {
            sqlparser::ast::CommentDef::WithEq(text)
            | sqlparser::ast::CommentDef::WithoutEq(text) => text.clone(),
        })
    });
    let (shard_row_id_bits, pre_split_regions, auto_id_cache, auto_random_base) =
        take_tidb_table_options(ctx);
    let auto_increment = lower_table_auto_increment(&create.table_options);
    Ok(Statement::CreateTable(CreateTableStmt {
        if_not_exists: create.if_not_exists,
        temporary: create.temporary,
        on_commit_delete_rows: matches!(
            create.on_commit,
            Some(sqlparser::ast::OnCommit::DeleteRows)
        ),
        table: object_table_name(&create.name)?,
        cols,
        indices,
        foreign_keys: lower_foreign_keys(&create.constraints)?,
        charset,
        collate,
        comment,
        partition: None,
        ttl: None,
        affinity: None,
        refer_table,
        select,
        shard_row_id_bits,
        pre_split_regions,
        auto_id_cache,
        auto_random_base,
        auto_increment,
        checks: Vec::new(),
        placement_policy: None,
    }))
}

/// TiDB rejects the MERGE `UNION=(...)` and `INSERT_METHOD` table options in
/// CREATE/ALTER TABLE (8232 / 8233); SealDB never implements them.
fn validate_table_option(name: &str) -> Result<()> {
    if name.eq_ignore_ascii_case("UNION") {
        return Err(Error::new(
            ERR_TABLE_OPTION_UNION_UNSUPPORTED,
            "CREATE/ALTER table with union option is not supported",
        ));
    }
    if name.eq_ignore_ascii_case("INSERT_METHOD") {
        return Err(Error::new(
            ERR_TABLE_OPTION_INSERT_METHOD_UNSUPPORTED,
            "CREATE/ALTER table with insert method option is not supported",
        ));
    }
    Ok(())
}

/// TiDB `ALTER TABLE … [DEFAULT] CHARSET|CHARACTER SET x [COLLATE y]` /
/// `[DEFAULT] COLLATE y`: the option itself is a table-default change SealDB
/// does not persist, but TiDB validates the names while building the spec, so
/// an unusable collation is 1273 (and an unknown charset 1115).
fn validate_alter_charset_option(name: &str, value: &str) -> Result<()> {
    let value = value.trim();
    if name.eq_ignore_ascii_case("COLLATE") {
        if let Some(err) = crate::charset::collation_validation_error(value) {
            return Err(err);
        }
    } else if name.eq_ignore_ascii_case("CHARSET") {
        let mut parts = value.split_whitespace();
        let charset = parts.next().unwrap_or_default().trim_matches(['\'', '"']);
        if !crate::charset::is_supported_charset(charset) {
            return Err(Error::new(
                ERR_UNKNOWN_CHARACTER_SET,
                format!("Unknown character set: '{charset}'"),
            ));
        }
        if let Some(word) = parts.next()
            && word.eq_ignore_ascii_case("COLLATE")
            && let Some(collate) = parts.next()
        {
            let collate = collate.trim_matches(['\'', '"']);
            if let Some(err) = crate::charset::collation_validation_error(collate) {
                return Err(err);
            }
        }
    }
    Ok(())
}

/// TiDB `AUTO_INCREMENT = n` table option: the raw digits, so the DDL layer can
/// report an unrepresentable value instead of a parse error.
fn lower_table_auto_increment(options: &sqlparser::ast::CreateTableOptions) -> Option<String> {
    use sqlparser::ast::{CreateTableOptions, SqlOption, Value};
    let CreateTableOptions::Plain(list) = options else {
        return None;
    };
    for opt in list {
        let SqlOption::KeyValue { key, value } = opt else {
            continue;
        };
        if !key.value.eq_ignore_ascii_case("AUTO_INCREMENT") {
            continue;
        }
        match value {
            sqlparser::ast::Expr::Value(v) => match &v.value {
                Value::Number(raw, _) => return Some(raw.clone()),
                Value::SingleQuotedString(raw) | Value::DoubleQuotedString(raw) => {
                    return Some(raw.clone());
                }
                _ => {}
            },
            sqlparser::ast::Expr::UnaryOp { op, expr } => {
                if matches!(op, sqlparser::ast::UnaryOperator::Minus)
                    && let sqlparser::ast::Expr::Value(v) = expr.as_ref()
                    && let Value::Number(raw, _) = &v.value
                {
                    return Some(format!("-{raw}"));
                }
            }
            _ => {}
        }
    }
    None
}

/// Reject the table options TiDB refuses in `CREATE TABLE`.
fn validate_create_table_options(options: &sqlparser::ast::CreateTableOptions) -> Result<()> {
    use sqlparser::ast::{CreateTableOptions, SqlOption};
    let CreateTableOptions::Plain(list) = options else {
        return Ok(());
    };
    for opt in list {
        match opt {
            SqlOption::KeyValue { key, .. } => validate_table_option(&key.value)?,
            SqlOption::NamedParenthesizedList(list) => validate_table_option(&list.key.value)?,
            _ => {}
        }
    }
    Ok(())
}

/// Table-level `DEFAULT CHARSET` / `COLLATE` options of `CREATE TABLE`.
///
/// TiDB validates here rather than at execution time, so the option order is
/// still visible: `COLLATE x CHARSET y` with mismatching charsets is a
/// conflicting declaration (1302), while `CHARSET x COLLATE y` checks that the
/// collation belongs to the charset (1253).
fn lower_table_charset_collate(
    options: &sqlparser::ast::CreateTableOptions,
) -> Result<(Option<String>, Option<String>)> {
    use sqlparser::ast::CreateTableOptions;
    let list = match options {
        CreateTableOptions::Plain(list) => list,
        _ => return Ok((None, None)),
    };
    let mut charset = None;
    let mut collate = None;
    let mut collate_seen_first = false;
    for opt in list {
        let sqlparser::ast::SqlOption::KeyValue { key, value } = opt else {
            continue;
        };
        let name = key.value.to_ascii_uppercase();
        let text = match value {
            sqlparser::ast::Expr::Value(v) => match &v.value {
                sqlparser::ast::Value::SingleQuotedString(s)
                | sqlparser::ast::Value::DoubleQuotedString(s) => s.clone(),
                other => other.to_string(),
            },
            other => other.to_string(),
        };
        let text = text.trim_matches(['\'', '"']).to_string();
        match name.as_str() {
            // `CHARSET` is shorthand for `CHARACTER SET`; a leading `DEFAULT`
            // is noise in the table options.
            "CHARSET" | "CHARACTER SET" | "DEFAULT CHARSET" | "DEFAULT CHARACTER SET" => {
                if !crate::charset::is_supported_charset(&text) {
                    return Err(Error::new(
                        ERR_UNKNOWN_CHARACTER_SET,
                        format!("Unknown character set: '{text}'"),
                    ));
                }
                charset = Some(text.to_ascii_lowercase())
            }
            "COLLATE" | "DEFAULT COLLATE" => {
                if let Some(err) = crate::charset::collation_validation_error(&text) {
                    return Err(err);
                }
                if charset.is_none() {
                    collate_seen_first = true;
                }
                collate = Some(text)
            }
            _ => {}
        }
    }
    if let (Some(charset), Some(collate)) = (&charset, &collate) {
        let parsed = crate::charset::Collation::parse(collate);
        if parsed.charset != *charset {
            if collate_seen_first {
                return Err(Error::new(
                    ERR_CONFLICTING_DECLARATIONS,
                    format!(
                        "Conflicting declarations: 'CHARACTER SET {}' and 'CHARACTER SET {}'",
                        parsed.charset, charset
                    ),
                ));
            }
            return Err(Error::new(
                ERR_COLLATION_CHARSET_MISMATCH,
                format!(
                    "COLLATION '{}' is not valid for CHARACTER SET '{}'",
                    parsed.name, charset
                ),
            ));
        }
    }
    Ok((charset, collate))
}

/// Table-level `COMMENT [=] '<text>'` option of `CREATE TABLE`.
fn lower_table_comment(options: &sqlparser::ast::CreateTableOptions) -> Option<String> {
    let sqlparser::ast::CreateTableOptions::Plain(list) = options else {
        return None;
    };
    list.iter().find_map(|opt| {
        if let sqlparser::ast::SqlOption::Comment(def) = opt {
            return Some(match def {
                sqlparser::ast::CommentDef::WithEq(text)
                | sqlparser::ast::CommentDef::WithoutEq(text) => text.clone(),
            });
        }
        let sqlparser::ast::SqlOption::KeyValue { key, value } = opt else {
            return None;
        };
        if !key.value.eq_ignore_ascii_case("COMMENT") {
            return None;
        }
        match value {
            sqlparser::ast::Expr::Value(v) => match &v.value {
                sqlparser::ast::Value::SingleQuotedString(s)
                | sqlparser::ast::Value::DoubleQuotedString(s) => Some(s.clone()),
                other => Some(other.to_string()),
            },
            other => Some(other.to_string().trim_matches(['\'', '"']).to_string()),
        }
    })
}

/// `FOREIGN KEY` constraints, in definition order (TiDB keeps them separate
/// from indexes in `TableInfo.ForeignKeys`).
fn lower_foreign_keys(constraints: &[TableConstraint]) -> Result<Vec<ForeignKeyDef>> {
    let mut fks = Vec::new();
    for constraint in constraints {
        let TableConstraint::ForeignKey(fk) = constraint else {
            continue;
        };
        fks.push(lower_foreign_key_constraint(fk)?);
    }
    Ok(fks)
}

fn lower_foreign_key_constraint(
    fk: &sqlparser::ast::ForeignKeyConstraint,
) -> Result<ForeignKeyDef> {
    let columns = fk
        .columns
        .iter()
        .map(|ident| ident.value.clone())
        .collect::<Vec<_>>();
    if columns.is_empty() {
        return Err(Error::unsupported("FOREIGN KEY without columns"));
    }
    let ref_table = object_table_name(&fk.foreign_table)?;
    Ok(ForeignKeyDef {
        name: fk
            .name
            .as_ref()
            .or(fk.index_name.as_ref())
            .map(|ident| ident.value.clone())
            .unwrap_or_default(),
        columns,
        ref_schema: ref_table.schema.clone(),
        ref_table: ref_table.name.clone(),
        ref_columns: fk
            .referred_columns
            .iter()
            .map(|ident| ident.value.clone())
            .collect(),
        on_update_cascade: matches!(
            fk.on_update,
            Some(sqlparser::ast::ReferentialAction::Cascade)
        ),
        on_delete_cascade: matches!(
            fk.on_delete,
            Some(sqlparser::ast::ReferentialAction::Cascade)
        ),
        on_update_set_null: matches!(
            fk.on_update,
            Some(sqlparser::ast::ReferentialAction::SetNull)
        ),
        on_update_set_default: matches!(
            fk.on_update,
            Some(sqlparser::ast::ReferentialAction::SetDefault)
        ),
        on_update_restrict: matches!(
            fk.on_update,
            Some(sqlparser::ast::ReferentialAction::Restrict)
        ),
        on_delete_set_null: matches!(
            fk.on_delete,
            Some(sqlparser::ast::ReferentialAction::SetNull)
        ),
        on_delete_set_default: matches!(
            fk.on_delete,
            Some(sqlparser::ast::ReferentialAction::SetDefault)
        ),
        on_delete_restrict: matches!(
            fk.on_delete,
            Some(sqlparser::ast::ReferentialAction::Restrict)
        ),
    })
}

fn lower_values(
    values: &Values,
    ctx: &ParseContext,
) -> Result<Vec<Vec<crate::ast::expressions::ExprNode>>> {
    values
        .rows
        .iter()
        .map(|row| row.iter().map(|x| lower_expr(x, ctx)).collect())
        .collect()
}

fn object_table_name(name: &ObjectName) -> Result<TableName> {
    let parts = object_name_parts(name)?;
    match parts.as_slice() {
        [table] => Ok(TableName::new(None, table.clone())),
        [schema, table] => Ok(TableName::new(Some(schema.clone()), table.clone())),
        _ => Err(Error::unsupported(format!("object name {name}"))),
    }
}

fn object_name_last(name: &ObjectName) -> Result<String> {
    object_name_parts(name)?
        .pop()
        .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "empty object name"))
}

/// Resolve SET target name + scope from sqlparser `ContextModifier` and/or
/// `@@GLOBAL.` / `@@SESSION.` object-name prefixes.
fn set_var_name_and_scope(
    name: &ObjectName,
    modifier: Option<ContextModifier>,
) -> Result<(String, SetVarScope)> {
    let mut parts = object_name_parts(name)?;
    if parts.is_empty() {
        return Err(Error::new(ERR_PARSE_ERROR, "empty SET variable name"));
    }
    let mut scope = match modifier {
        Some(ContextModifier::Global) => SetVarScope::Global,
        Some(ContextModifier::Session) | Some(ContextModifier::Local) | None => {
            SetVarScope::Session
        }
    };
    if parts.len() >= 2 {
        let head = parts[0].trim_start_matches('@').to_ascii_lowercase();
        if head == "global" {
            scope = SetVarScope::Global;
            parts.remove(0);
        } else if head == "session" || head == "local" {
            scope = SetVarScope::Session;
            parts.remove(0);
        }
    }
    // Keep leading `@` for user vars (`SET @a = 1`); `apply_set` strips
    // `@`/`@@` when matching system variable names. Component sysvars keep
    // their dotted prefix (`validate_password.enable`), so join every part
    // instead of keeping only the last one.
    let raw = parts.join(".");
    Ok((raw, scope))
}

fn schema_name_last(name: &SchemaName) -> Result<String> {
    match name {
        SchemaName::Simple(name) => object_name_last(name),
        other => Err(Error::unsupported(format!("schema name {other}"))),
    }
}

fn object_name_parts(name: &ObjectName) -> Result<Vec<String>> {
    name.0
        .iter()
        .map(|part| {
            part.as_ident()
                .map(|ident| ident.value.clone())
                .ok_or_else(|| Error::unsupported(format!("object name part {part}")))
        })
        .collect()
}

fn lower_select_item(item: &SelectItem, ctx: &ParseContext) -> Result<SelectField> {
    match item {
        SelectItem::UnnamedExpr(expr) => Ok(SelectField {
            hidden: false,
            expr: lower_expr(expr, ctx)?,
            as_name: None,
            orig_text: None,
        }),
        SelectItem::ExprWithAlias { expr, alias } => Ok(SelectField {
            hidden: false,
            expr: lower_expr(expr, ctx)?,
            as_name: Some(alias.value.clone()),
            orig_text: None,
        }),
        SelectItem::ExprWithAliases { expr, aliases } => Ok(SelectField {
            hidden: false,
            expr: lower_expr(expr, ctx)?,
            as_name: aliases.first().map(|a| a.value.clone()),
            orig_text: None,
        }),
        SelectItem::Wildcard(_) => Ok(SelectField {
            hidden: false,
            expr: ExprNode::Value(ValueExpr {
                datum: Datum::Bytes(b"*".to_vec()),
            }),
            as_name: None,
            orig_text: None,
        }),
        // `t1.*` keeps the qualifier so only that table's columns are projected.
        SelectItem::QualifiedWildcard(kind, _) => {
            let table = match kind {
                sqlparser::ast::SelectItemQualifiedWildcardKind::ObjectName(name) => name
                    .0
                    .last()
                    .map(|p| match p {
                        sqlparser::ast::ObjectNamePart::Identifier(id) => id.value.clone(),
                        other => other.to_string(),
                    })
                    .unwrap_or_default(),
                _ => String::new(),
            };
            Ok(SelectField {
                hidden: false,
                expr: ExprNode::Column(crate::ast::expressions::ColumnNameExpr {
                    corr_agg_placeholder: false,
                    schema: None,
                    table: Some(table),
                    name: "*".to_string(),
                }),
                as_name: None,
                orig_text: None,
            })
        }
    }
}

/// TiDB `buildBetween` resolves one comparison type for all three operands
/// (`ResolveType4Between`) and only then builds `a >= x AND a <= y`. The parser
/// has no column types yet, so the `BETWEEN` stays a single node: planning
/// (`fold_homogeneous_between`) and the executor resolve the shared type, and
/// EXPLAIN / pruning / selectivity treat it as the two range comparisons.
fn between_node(inner: ExprNode, low: ExprNode, high: ExprNode, negated: bool) -> ExprNode {
    ExprNode::Between(BetweenExpr {
        expr: Box::new(inner),
        low: Box::new(low),
        high: Box::new(high),
        not: negated,
    })
}

/// Split an `INTERVAL` spec into (value, unit).
///
/// `rewrite_mysql_interval_minute_second` tags every quoted literal with
/// `SEALDB_MS:` and turns composite units into
/// `__sealdb_interval_composite(<value>, 'HOUR_MINUTE') MICROSECOND`, which
/// sqlparser parses as an `Interval` on a call with unit `MICROSECOND`.
fn lower_interval_parts(iv: &Interval, ctx: &ParseContext) -> Result<(ExprNode, String)> {
    let unit = iv
        .leading_field
        .as_ref()
        .map(|f| f.to_string())
        .unwrap_or_else(|| "DAY".to_string());
    if let Expr::Function(f) = iv.value.as_ref()
        && f.name
            .to_string()
            .eq_ignore_ascii_case(internal::INTERVAL_COMPOSITE)
        && let FunctionArguments::List(list) = &f.args
        && let [
            FunctionArg::Unnamed(FunctionArgExpr::Expr(arg)),
            FunctionArg::Unnamed(FunctionArgExpr::Expr(unit_expr)),
        ] = list.args.as_slice()
    {
        let unit = match unit_expr {
            Expr::Value(v) => match &v.value {
                Value::SingleQuotedString(s) | Value::DoubleQuotedString(s) => {
                    s.to_ascii_uppercase()
                }
                _ => unit_expr.to_string().to_ascii_uppercase(),
            },
            _ => unit_expr.to_string().to_ascii_uppercase(),
        };
        return Ok((lower_expr(arg, ctx)?, unit));
    }
    let value = match iv.value.as_ref() {
        Expr::Value(v) => match &v.value {
            Value::SingleQuotedString(s) | Value::DoubleQuotedString(s) => {
                match s.strip_prefix("SEALDB_MS:") {
                    Some(rest) => ExprNode::Value(ValueExpr {
                        datum: Datum::Bytes(rest.as_bytes().to_vec()),
                    }),
                    None => lower_expr(&iv.value, ctx)?,
                }
            }
            _ => lower_expr(&iv.value, ctx)?,
        },
        _ => lower_expr(&iv.value, ctx)?,
    };
    Ok((value, unit))
}

/// Operators that bind tighter than sqlparser's generic `->`/`->>`
/// precedence (PostgreSQL `PgOther`, 21) but looser than MySQL's JSON arrow
/// operators. Used to re-associate `col->'$.a' + 1` into
/// `(col->'$.a') + 1`.
fn arrow_lifts_higher(op: &BinaryOperator) -> bool {
    matches!(
        op,
        BinaryOperator::Plus
            | BinaryOperator::Minus
            | BinaryOperator::Multiply
            | BinaryOperator::Divide
            | BinaryOperator::Modulo
            | BinaryOperator::StringConcat
            | BinaryOperator::DuckIntegerDivide
            | BinaryOperator::MyIntegerDivide
            | BinaryOperator::BitwiseAnd
            | BinaryOperator::BitwiseXor
            | BinaryOperator::BitwiseOr
            | BinaryOperator::PGBitwiseShiftLeft
            | BinaryOperator::PGBitwiseShiftRight
            | BinaryOperator::PGBitwiseXor
            | BinaryOperator::Arrow
            | BinaryOperator::LongArrow
    )
}

/// Attach `left op right` to the leftmost operand of `right` when `right` is
/// a higher-precedence binary chain, yielding `(left op head) tail...`.
fn attach_json_arrow(left: Expr, op: BinaryOperator, right: Expr) -> Expr {
    match right {
        Expr::BinaryOp {
            left: right_left,
            op: right_op,
            right: right_right,
        } if arrow_lifts_higher(&right_op) => Expr::BinaryOp {
            left: Box::new(attach_json_arrow(left, op, *right_left)),
            op: right_op,
            right: right_right,
        },
        other => Expr::BinaryOp {
            left: Box::new(left),
            op,
            right: Box::new(other),
        },
    }
}

fn fix_json_arrow_precedence(left: &Expr, op: &BinaryOperator, right: &Expr) -> Option<Expr> {
    if !matches!(op, BinaryOperator::Arrow | BinaryOperator::LongArrow) {
        return None;
    }
    let Expr::BinaryOp { op: right_op, .. } = right else {
        return None;
    };
    if !arrow_lifts_higher(right_op) {
        return None;
    }
    Some(attach_json_arrow(left.clone(), op.clone(), right.clone()))
}

fn is_comparison_operator(op: &BinaryOperator) -> bool {
    matches!(
        op,
        BinaryOperator::Eq
            | BinaryOperator::NotEq
            | BinaryOperator::Lt
            | BinaryOperator::LtEq
            | BinaryOperator::Gt
            | BinaryOperator::GtEq
            | BinaryOperator::Spaceship
    )
}

/// `@v` (single `@`, not a system variable).
fn is_user_var_expr(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Identifier(id) if id.value.starts_with('@') && !id.value.starts_with("@@")
    )
}

/// Lower MySQL's `@v := expr` operator. The session evaluates it per row (user
/// variables live in an eval-time store), so it lowers to a builtin that carries
/// the target name as a literal instead of a column reference.
fn lower_user_var_assignment(
    left: &Expr,
    right: &Expr,
    op: &BinaryOperator,
    ctx: &ParseContext,
) -> Result<ExprNode> {
    let target = lower_expr(left, ctx)?;
    let ExprNode::Column(col) = target else {
        return Err(Error::unsupported(format!("operator {op}")));
    };
    if col.table.is_some() || !col.name.starts_with('@') || col.name.starts_with("@@") {
        return Err(Error::unsupported(format!("operator {op}")));
    }
    Ok(ExprNode::Func(FuncCallExpr {
        name: internal::VAR_ASSIGN.to_string(),
        args: vec![
            ExprNode::Value(ValueExpr {
                datum: Datum::Bytes(col.name.into_bytes()),
            }),
            lower_expr(right, ctx)?,
        ],
        distinct: false,
        order_by: Vec::new(),
        separator: None,
    }))
}

fn lower_expr(expr: &Expr, ctx: &ParseContext) -> Result<ExprNode> {
    match expr {
        Expr::Value(v) => Ok(ExprNode::Value(ValueExpr {
            datum: lower_value(&v.value)?,
        })),
        // `_utf8mb4'…'` / `_binary '…'`: a charset introducer on a string
        // literal. TiDB keeps the literal value and uses the introducer only
        // for the literal's charset/collation. The parser accepts any
        // `_<name>` prefix, so the supported set is enforced here: `_gbk'…'`
        // raises 1115 even though `charset gbk` is a valid table option.
        Expr::Prefixed { prefix, value } if prefix.value.starts_with('_') => {
            let introducer = prefix
                .value
                .trim_start_matches('_')
                .trim_matches(['`', '\'', '"'])
                .to_ascii_lowercase();
            if !crate::charset::is_supported_introducer(&introducer) {
                return Err(Error::new(
                    ERR_UNKNOWN_CHARACTER_SET,
                    format!("Unsupported character introducer: '{introducer}'"),
                ));
            }
            let literal = ExprNode::Value(ValueExpr {
                datum: lower_value_from_expr(value)?,
            });
            // `_utf8mb4'…'` carries its own default collation
            // (`@@default_collation_for_utf8mb4`), which `COLLATION()` and
            // comparison collation derivation must see. Keep a transparent
            // wrapper for that introducer instead of dropping it like the
            // other introducers.
            if introducer == "utf8mb4" {
                return Ok(ExprNode::Func(FuncCallExpr::new(
                    internal::UTF8MB4_LITERAL,
                    vec![literal],
                    false,
                )));
            }
            if introducer != "binary" && introducer != "utf8mb3" && introducer != "utf8" {
                return Ok(ExprNode::Func(FuncCallExpr::new(
                    internal::CHARSET_LITERAL,
                    vec![
                        literal,
                        ExprNode::Value(ValueExpr {
                            datum: Datum::Bytes(introducer.into_bytes()),
                        }),
                    ],
                    false,
                )));
            }
            Ok(literal)
        }
        Expr::BinaryOp { left, op, right } => {
            // MySQL/TiDB assignment operator `@v := expr`. The session
            // evaluates it per row (user variables live in an eval-time store),
            // so it lowers to a builtin that carries the target name as a
            // literal instead of a column reference.
            if matches!(op, BinaryOperator::Assignment) {
                // sqlparser binds `:=` like `=`, so TiDB's
                // `BoolPri CompareOp @v := PredicateExpr`
                // (`c = @v := 1`) arrives as `(c = @v) := 1`. TiDB parses the
                // assignment on the variable, i.e. `c = (@v := 1)`.
                if let Expr::BinaryOp {
                    left: cmp_left,
                    op: cmp_op,
                    right: cmp_right,
                } = left.as_ref()
                    && is_comparison_operator(cmp_op)
                    && is_user_var_expr(cmp_right)
                {
                    let assigned = lower_user_var_assignment(cmp_right, right, op, ctx)?;
                    return Ok(ExprNode::Binary(BinaryOpExpr {
                        op: lower_binary_op(cmp_op)?,
                        left: Box::new(lower_expr(cmp_left, ctx)?),
                        right: Box::new(assigned),
                        single_cnf_item: false,
                    }));
                }
                return lower_user_var_assignment(left, right, op, ctx);
            }
            // MySQL JSON arrow operators: `doc -> path` = `JSON_EXTRACT(doc,
            // path)` returning JSON, `doc ->> path` additionally unquotes to a
            // string.
            if matches!(op, BinaryOperator::Arrow | BinaryOperator::LongArrow) {
                // sqlparser binds `->` looser than `+`/`*` (PostgreSQL's
                // generic operator precedence), so `col->'$.a' + 1` arrives
                // as `col -> ('$.a' + 1)`. MySQL binds `->` tighter than
                // arithmetic; rebuild the tree with the arrow attached to the
                // leftmost operand of the trailing operation.
                if let Some(fixed) = fix_json_arrow_precedence(left, op, right) {
                    return lower_expr(&fixed, ctx);
                }
                let extract = ExprNode::Func(FuncCallExpr {
                    name: "json_extract".to_string(),
                    args: vec![lower_expr(left, ctx)?, lower_expr(right, ctx)?],
                    distinct: false,
                    order_by: Vec::new(),
                    separator: None,
                });
                return Ok(if matches!(op, BinaryOperator::LongArrow) {
                    ExprNode::Func(FuncCallExpr {
                        name: "json_unquote".to_string(),
                        args: vec![extract],
                        distinct: false,
                        order_by: Vec::new(),
                        separator: None,
                    })
                } else {
                    extract
                });
            }
            Ok(ExprNode::Binary(BinaryOpExpr {
                op: lower_binary_op(op)?,
                left: Box::new(lower_expr(left, ctx)?),
                right: Box::new(lower_expr(right, ctx)?),
                single_cnf_item: false,
            }))
        }
        Expr::UnaryOp { op, expr } => {
            let lowered_op = lower_unary_op(op)?;
            // `HIGH_NOT_PRECEDENCE`: `NOT x BETWEEN a AND b` binds as
            // `(NOT x) BETWEEN a AND b`, so the negation wraps the operand
            // before the `BETWEEN` range comparisons are built.
            if matches!(lowered_op, Op::Not | Op::Not2)
                && ctx.high_not_precedence.get()
                && let Expr::Between {
                    expr: inner,
                    negated: false,
                    low,
                    high,
                } = expr.as_ref()
            {
                let negated_inner = ExprNode::Unary(UnaryOpExpr {
                    op: lowered_op,
                    expr: Box::new(lower_expr(inner, ctx)?),
                });
                return Ok(between_node(
                    negated_inner,
                    lower_expr(low, ctx)?,
                    lower_expr(high, ctx)?,
                    false,
                ));
            }
            Ok(ExprNode::Unary(UnaryOpExpr {
                op: lowered_op,
                expr: Box::new(lower_expr(expr, ctx)?),
            }))
        }
        Expr::Nested(inner) => lower_expr(inner, ctx),
        Expr::Cast {
            expr, data_type, ..
        } => {
            check_cast_temporal_precision(data_type)?;
            if let DataType::Decimal(info) | DataType::Numeric(info) = data_type
                && let sqlparser::ast::ExactNumberInfo::PrecisionAndScale(p, s) = info
                && *s > *p as i64
            {
                return Err(Error::new(
                    ERR_M_BIGGER_THAN_D,
                    format!(
                        "For float(M,D), double(M,D) or decimal(M,D), M must be >= D (column '{}').",
                        expr
                    ),
                ));
            }
            let target = data_type_name(data_type);
            check_array_cast_allowed(&target, ctx)?;
            Ok(ExprNode::Cast(FuncCastExpr {
                expr: Box::new(lower_expr(expr, ctx)?),
                target,
                json: false,
            }))
        }
        // `expr COLLATE <name>` keeps the value; the collation is static
        // metadata (`COLLATION()`, collation aggregation, weight strings).
        Expr::Collate { expr, collation } => {
            let name = collation.to_string();
            if let Some(err) = crate::charset::collation_validation_error(&name) {
                return Err(err);
            }
            lower_collate_using(internal::COLLATE, expr, &name, ctx)
        }
        // `CONVERT(expr USING <charset>)`: charset conversion with metadata
        // only (storage keeps UTF-8 bytes in this engine).
        Expr::Convert {
            is_try: false,
            expr,
            data_type: None,
            charset: Some(charset),
            ..
        } => {
            let name = charset
                .to_string()
                .trim_matches(['"', '`', '\''])
                .to_string();
            if !crate::charset::is_supported_charset(&name) {
                return Err(Error::new(
                    ERR_UNKNOWN_CHARACTER_SET,
                    format!("Unknown character set: '{name}'"),
                ));
            }
            lower_collate_using(internal::CONVERT_USING, expr, &name, ctx)
        }
        // `CONVERT(expr, type)` is `CAST(expr AS type)` in MySQL; the
        // `USING charset` form has no CAST equivalent and is a metadata-only
        // string function here.
        Expr::Convert {
            is_try: false,
            expr,
            data_type: Some(data_type),
            charset: None,
            ..
        } => {
            let target = data_type_name(data_type);
            check_array_cast_allowed(&target, ctx)?;
            Ok(ExprNode::Cast(FuncCastExpr {
                expr: Box::new(lower_expr(expr, ctx)?),
                target,
                json: false,
            }))
        }
        Expr::TypedString(ts) => lower_typed_string(ts, ctx),
        Expr::Interval(iv) => {
            // Bare INTERVAL is only meaningful inside DATE_ADD/DATE_SUB; keep as
            // a 2-arg synthetic call for restore/eval diagnostics.
            let (value, unit) = lower_interval_parts(iv, ctx)?;
            Ok(ExprNode::Func(FuncCallExpr {
                name: internal::INTERVAL.to_string(),
                args: vec![
                    value,
                    ExprNode::Value(ValueExpr {
                        datum: Datum::Bytes(unit.into_bytes()),
                    }),
                ],
                distinct: false,
                order_by: Vec::new(),
                separator: None,
            }))
        }
        Expr::Function(func) => lower_function(func, ctx),
        // `EXTRACT(<field> FROM <expr>)`: TiDB `builtinExtractSig`, kept as a
        // two-argument builtin so the unit survives into the evaluator.
        Expr::Extract {
            field, expr: inner, ..
        } => Ok(ExprNode::Func(FuncCallExpr {
            name: "extract".to_string(),
            args: vec![
                ExprNode::Value(ValueExpr {
                    datum: Datum::Bytes(field.to_string().to_ascii_lowercase().into_bytes()),
                }),
                lower_expr(inner, ctx)?,
            ],
            distinct: false,
            order_by: Vec::new(),
            separator: None,
        })),
        // sqlparser lowers `FLOOR(x)` / `CEIL(x)` to dedicated variants.
        Expr::Floor { expr: inner, field } | Expr::Ceil { expr: inner, field } => {
            let name = if matches!(expr, Expr::Floor { .. }) {
                "floor"
            } else {
                "ceil"
            };
            let args = vec![lower_expr(inner, ctx)?];
            if !matches!(
                field,
                sqlparser::ast::CeilFloorKind::DateTimeField(
                    sqlparser::ast::DateTimeField::NoDateTime
                )
            ) {
                return Err(Error::unsupported(format!("expression {expr}")));
            }
            Ok(ExprNode::Func(FuncCallExpr {
                name: name.to_string(),
                args,
                distinct: false,
                order_by: Vec::new(),
                separator: None,
            }))
        }
        Expr::Identifier(ident) if ident.value.eq_ignore_ascii_case("null") => {
            Ok(ExprNode::Value(ValueExpr { datum: Datum::Null }))
        }
        Expr::Identifier(ident) => Ok(ExprNode::Column(crate::ast::expressions::ColumnNameExpr {
            corr_agg_placeholder: false,
            schema: None,
            table: None,
            name: ident.value.clone(),
        })),
        Expr::CompoundIdentifier(parts) => {
            let names: Vec<String> = parts.iter().map(|p| p.value.clone()).collect();
            let (schema, table, name) = match names.as_slice() {
                [name] => (None, None, name.clone()),
                [table, name] => {
                    let key = table.to_ascii_lowercase();
                    let dup = ctx.oracle_dup_derived.borrow().iter().any(|d| d == &key);
                    if dup {
                        (None, None, name.clone())
                    } else {
                        (None, Some(table.clone()), name.clone())
                    }
                }
                [schema, table, name] => (Some(schema.clone()), Some(table.clone()), name.clone()),
                _ => return Err(Error::unsupported(format!("column name {expr}"))),
            };
            Ok(ExprNode::Column(crate::ast::expressions::ColumnNameExpr {
                corr_agg_placeholder: false,
                schema,
                table,
                name,
            }))
        }
        Expr::Exists { subquery, negated } => {
            let query = lower_result_set(subquery, ctx)?;
            Ok(ExprNode::Exists(ExistsExpr {
                not: *negated,
                query: Box::new(query),
            }))
        }
        Expr::InSubquery {
            expr,
            subquery,
            negated,
        } => {
            let query = lower_result_set(subquery, ctx)?;
            Ok(ExprNode::InSubquery(InSubqueryExpr {
                expr: Box::new(lower_expr(expr, ctx)?),
                not: *negated,
                query: Box::new(query),
                all_ne: false,
            }))
        }
        Expr::InList {
            expr,
            list,
            negated,
        } => {
            let left = Box::new(lower_expr(expr, ctx)?);
            let list = list
                .iter()
                .map(|x| lower_expr(x, ctx))
                .collect::<Result<Vec<_>>>()?;
            // MySQL rejects IN operands whose row arity differs from the left
            // operand, even when no rows are scanned: `(a, b) IN (1, 2)`.
            let arity = |node: &ExprNode| match node {
                ExprNode::Row(row) => row.exprs.len(),
                _ => 1,
            };
            let expected = arity(&left);
            for item in &list {
                if arity(item) != expected {
                    return Err(Error::new(
                        ERR_OPERAND_COLUMNS,
                        format!("Operand should contain {expected} column(s)"),
                    ));
                }
            }
            // TiDB `inToExpression`: a one-element IN list is not kept as IN,
            // it becomes an equality (`a IN (x)` → `a = x`), which also lets
            // partition pruning and range scans see the constant.
            if list.len() == 1
                && !ctx.preserve_in_list.get()
                && matches!(*left, ExprNode::Column(_))
            {
                let right = list.into_iter().next().expect("one element");
                return Ok(ExprNode::Binary(BinaryOpExpr {
                    op: if *negated { Op::Ne } else { Op::Eq },
                    left,
                    right: Box::new(right),
                    single_cnf_item: false,
                }));
            }
            Ok(ExprNode::InList(InListExpr {
                expr: left,
                not: *negated,
                list,
            }))
        }
        Expr::Between {
            expr,
            negated,
            low,
            high,
        } => Ok(between_node(
            lower_expr(expr, ctx)?,
            lower_expr(low, ctx)?,
            lower_expr(high, ctx)?,
            *negated,
        )),
        Expr::Like {
            negated,
            expr,
            pattern,
            escape_char,
            ..
        } => {
            if let Some(escape) = escape_char {
                let flags = if *negated { 1 } else { 0 };
                return Ok(ExprNode::Func(FuncCallExpr {
                    name: internal::LIKE_ESCAPE.to_string(),
                    args: vec![
                        lower_expr(escape, ctx)?,
                        lower_expr(expr, ctx)?,
                        lower_expr(pattern, ctx)?,
                        ExprNode::Value(ValueExpr {
                            datum: sealdb_types::Datum::I64(flags),
                        }),
                        ExprNode::Value(ValueExpr {
                            datum: sealdb_types::Datum::I64(0),
                        }),
                    ],
                    distinct: false,
                    order_by: Vec::new(),
                    separator: None,
                }));
            }
            Ok(ExprNode::Like(PatternLikeExpr {
                expr: Box::new(lower_expr(expr, ctx)?),
                not: *negated,
                pattern: Box::new(lower_expr(pattern, ctx)?),
                ci: false,
            }))
        }
        // MySQL `RLIKE` / `REGEXP` (`a RLIKE 'x'`): TiDB builds
        // `regexp(a, 'x')`, negated as `not(istrue_with_null(regexp(...)))`.
        Expr::RLike {
            negated,
            expr,
            pattern,
            ..
        } => {
            let call = ExprNode::Func(FuncCallExpr {
                name: "regexp".to_string(),
                args: vec![lower_expr(expr, ctx)?, lower_expr(pattern, ctx)?],
                distinct: false,
                order_by: Vec::new(),
                separator: None,
            });
            Ok(if *negated {
                ExprNode::Unary(UnaryOpExpr {
                    op: Op::Not,
                    expr: Box::new(call),
                })
            } else {
                call
            })
        }
        Expr::ILike {
            negated,
            expr,
            pattern,
            escape_char,
            ..
        } => {
            if let Some(escape) = escape_char {
                let flags = if *negated { 1 } else { 0 };
                return Ok(ExprNode::Func(FuncCallExpr {
                    name: internal::LIKE_ESCAPE.to_string(),
                    args: vec![
                        lower_expr(escape, ctx)?,
                        lower_expr(expr, ctx)?,
                        lower_expr(pattern, ctx)?,
                        ExprNode::Value(ValueExpr {
                            datum: sealdb_types::Datum::I64(flags),
                        }),
                        ExprNode::Value(ValueExpr {
                            datum: sealdb_types::Datum::I64(2),
                        }),
                    ],
                    distinct: false,
                    order_by: Vec::new(),
                    separator: None,
                }));
            }
            Ok(ExprNode::Like(PatternLikeExpr {
                expr: Box::new(lower_expr(expr, ctx)?),
                not: *negated,
                pattern: Box::new(lower_expr(pattern, ctx)?),
                ci: true,
            }))
        }
        Expr::Case {
            operand,
            conditions,
            else_result,
            ..
        } => Ok(ExprNode::Case(CaseExpr {
            operand: operand
                .as_ref()
                .map(|operand| lower_expr(operand, ctx).map(Box::new))
                .transpose()?,
            when_then: conditions
                .iter()
                .map(|when| {
                    Ok((
                        lower_expr(&when.condition, ctx)?,
                        lower_expr(&when.result, ctx)?,
                    ))
                })
                .collect::<Result<Vec<_>>>()?,
            else_expr: else_result
                .as_ref()
                .map(|branch| lower_expr(branch, ctx).map(Box::new))
                .transpose()?,
        })),
        Expr::IsNull(expr) => Ok(ExprNode::IsNull(IsNullExpr {
            expr: Box::new(lower_expr(expr, ctx)?),
            not: false,
        })),
        Expr::IsNotNull(expr) => Ok(ExprNode::IsNull(IsNullExpr {
            expr: Box::new(lower_expr(expr, ctx)?),
            not: true,
        })),
        // `expr IS [NOT] TRUE|FALSE|UNKNOWN` — boolean predicates, lowered to
        // scalar functions so the evaluator/planner can see the operand.
        Expr::IsTrue(expr) => lower_is_truth(expr, "istrue", ctx),
        Expr::IsNotTrue(expr) => lower_is_truth(expr, "isnottrue", ctx),
        Expr::IsFalse(expr) => lower_is_truth(expr, "isfalse", ctx),
        Expr::IsNotFalse(expr) => lower_is_truth(expr, "isnotfalse", ctx),
        Expr::IsUnknown(expr) => lower_is_truth(expr, "isunknown", ctx),
        Expr::IsNotUnknown(expr) => lower_is_truth(expr, "isnotunknown", ctx),
        // `POSITION(substr IN str)`: TiDB lowers it to the `position` builtin,
        // which shares LOCATE's operand order (needle, haystack).
        Expr::Position { expr, r#in } => Ok(ExprNode::Func(FuncCallExpr {
            name: "position".to_string(),
            args: vec![lower_expr(expr, ctx)?, lower_expr(r#in, ctx)?],
            distinct: false,
            order_by: Vec::new(),
            separator: None,
        })),
        Expr::Subquery(subquery) => {
            let query = lower_result_set(subquery, ctx)?;
            Ok(ExprNode::ScalarSubquery(ScalarSubqueryExpr {
                query: Box::new(query),
            }))
        }
        Expr::Substring {
            expr,
            substring_from,
            substring_for,
            shorthand,
            ..
        } => {
            let mut args = vec![lower_expr(expr, ctx)?];
            args.push(match substring_from {
                Some(from) => lower_expr(from, ctx)?,
                None => ExprNode::Value(ValueExpr {
                    datum: Datum::I64(1),
                }),
            });
            if let Some(len) = substring_for {
                args.push(lower_expr(len, ctx)?);
            }
            Ok(ExprNode::Func(FuncCallExpr {
                // TiDB keeps the written spelling: `substr` and `substring` are
                // distinct builtins, and EXPLAIN prints the function the user
                // named (`substr(…)` vs `substring(…)`).
                name: if *shorthand { "substr" } else { "substring" }.to_string(),
                args,
                distinct: false,
                order_by: Vec::new(),
                separator: None,
            }))
        }
        // `TRIM([BOTH|LEADING|TRAILING] [what] FROM str)`: the internal AST
        // keeps only (name, args), so a directional trim becomes a marker call
        // with the trim string as the second argument (space when omitted).
        Expr::Trim {
            expr,
            trim_where,
            trim_what,
            trim_characters,
        } => {
            let _ = trim_characters;
            let value = lower_expr(expr, ctx)?;
            let direction = trim_where.map(|w| match w {
                sqlparser::ast::TrimWhereField::Both => "both",
                sqlparser::ast::TrimWhereField::Leading => "leading",
                sqlparser::ast::TrimWhereField::Trailing => "trailing",
            });
            let what = match trim_what {
                Some(what) => Some(lower_expr(what, ctx)?),
                None => None,
            };
            match (direction, what) {
                (None, None) => Ok(ExprNode::Func(FuncCallExpr {
                    name: "trim".to_string(),
                    args: vec![value],
                    distinct: false,
                    order_by: Vec::new(),
                    separator: None,
                })),
                (dir, what) => {
                    let dir = dir.unwrap_or("both");
                    Ok(ExprNode::Func(FuncCallExpr {
                        name: match dir {
                            "leading" => internal::TRIM_LEADING,
                            "trailing" => internal::TRIM_TRAILING,
                            _ => internal::TRIM_BOTH,
                        }
                        .to_string(),
                        args: vec![
                            value,
                            what.unwrap_or(ExprNode::Value(ValueExpr {
                                datum: Datum::Bytes(b" ".to_vec()),
                            })),
                        ],
                        distinct: false,
                        order_by: Vec::new(),
                        separator: None,
                    }))
                }
            }
        }
        Expr::AnyOp {
            left,
            compare_op,
            right,
            ..
        } => lower_quantified_cmp(left, compare_op, right, false, ctx),
        Expr::AllOp {
            left,
            compare_op,
            right,
        } => lower_quantified_cmp(left, compare_op, right, true, ctx),
        // Row constructor `(a, b)`: only legal as an `IN` / quantified
        // subquery operand; validation happens in the planner.
        Expr::Tuple(exprs) => Ok(ExprNode::Row(crate::ast::expressions::RowExpr {
            exprs: exprs
                .iter()
                .map(|x| lower_expr(x, ctx))
                .collect::<Result<Vec<_>>>()?,
        })),
        other => Err(Error::new(
            ERR_UNSUPPORTED,
            format!("expression {other} is not available in this phase"),
        )),
    }
}

/// `expr COLLATE name` / `CONVERT(expr USING charset)` → a one-value metadata
/// wrapper. Both keep the operand's bytes and only change the static
/// charset/collation information used by `COLLATION()` and by the
/// collation-aggregation rules.
fn lower_collate_using(
    func_name: &str,
    expr: &Expr,
    name: &str,
    ctx: &ParseContext,
) -> Result<ExprNode> {
    Ok(ExprNode::Func(FuncCallExpr {
        name: func_name.to_string(),
        args: vec![
            lower_expr(expr, ctx)?,
            ExprNode::Value(ValueExpr {
                datum: Datum::Bytes(name.trim_matches('`').as_bytes().to_vec()),
            }),
        ],
        distinct: false,
        order_by: Vec::new(),
        separator: None,
    }))
}

/// `expr IS [NOT] TRUE|FALSE|UNKNOWN` → dedicated scalar function call; the
/// `FuncCallExpr::restore` round-trips the original spelling.
fn lower_is_truth(expr: &Expr, name: &str, ctx: &ParseContext) -> Result<ExprNode> {
    Ok(ExprNode::Func(FuncCallExpr {
        name: name.to_string(),
        args: vec![lower_expr(expr, ctx)?],
        distinct: false,
        order_by: Vec::new(),
        separator: None,
    }))
}

fn lower_function_arg(arg: &FunctionArg, ctx: &ParseContext) -> Result<ExprNode> {
    match arg {
        FunctionArg::Unnamed(FunctionArgExpr::Expr(expr))
        | FunctionArg::Named {
            arg: FunctionArgExpr::Expr(expr),
            ..
        } => lower_expr(expr, ctx),
        FunctionArg::Unnamed(FunctionArgExpr::Wildcard)
        | FunctionArg::Unnamed(FunctionArgExpr::WildcardWithOptions(_)) => {
            Ok(ExprNode::Value(ValueExpr {
                datum: Datum::Bytes(b"*".to_vec()),
            }))
        }
        _ => Err(Error::unsupported("function argument form")),
    }
}

fn lower_typed_string(ts: &TypedString, ctx: &ParseContext) -> Result<ExprNode> {
    let raw = ts
        .value
        .clone()
        .into_string()
        .ok_or_else(|| Error::unsupported(format!("typed string {}", ts)))?;
    let time = match &ts.data_type {
        DataType::Timestamp(_, _) | DataType::Datetime(_) => parse_timestamp_literal(&raw)?,
        DataType::Date => {
            let time = parse_date_literal(&raw)?;
            let zero_date = time.year == 0 && time.month == 0 && time.day == 0;
            let zero_part = !zero_date && (time.month == 0 || time.day == 0);
            if (ctx.no_zero_date.get() && zero_date) || (ctx.no_zero_in_date.get() && zero_part) {
                return Err(Error::new(
                    sealdb_errno::ERR_TRUNCATED_WRONG_VALUE,
                    format!("Incorrect date value: '{raw}'"),
                ));
            }
            time
        }
        DataType::Time(_, _) => parse_time_literal(&raw)?,
        other => {
            return Err(Error::unsupported(format!("typed string type {other}")));
        }
    };
    Ok(ExprNode::Value(ValueExpr {
        datum: Datum::Time(time),
    }))
}

fn lower_function(func: &Function, ctx: &ParseContext) -> Result<ExprNode> {
    let raw_name = func.name.to_string();
    // AU-008: synthetic internal functions are not SQL builtins. Lowering
    // constructs them from dedicated syntax nodes; a user-authored call that
    // still arrives as `Expr::Function` must report TiDB's 1305. Rewriter
    // markers are exempt here because the text rewrites inject them after the
    // pre-parse scan; they are converted to ordinary nodes below, or rejected
    // at the generic fallthrough if they were not produced by a rewrite.
    if internal::is_lowering_internal_function(&raw_name) {
        return Err(unknown_function_error(&raw_name));
    }
    if let Some(over) = &func.over {
        return lower_window_func(func, over, ctx);
    }
    let name = raw_name;
    let upper = name.to_ascii_uppercase();
    // MySQL row constructor: `ROW(a, b)` is the same as `(a, b)`.
    if upper == "ROW" {
        let exprs = match &func.args {
            FunctionArguments::List(list) => list
                .args
                .iter()
                .map(|x| lower_function_arg(x, ctx))
                .collect::<Result<Vec<_>>>()?,
            _ => Vec::new(),
        };
        return Ok(ExprNode::Row(crate::ast::expressions::RowExpr { exprs }));
    }
    // DATE_ADD/DATE_SUB(expr, INTERVAL n UNIT) → Func(expr, n, unit)
    if matches!(
        upper.as_str(),
        "DATE_ADD" | "DATE_SUB" | "ADDDATE" | "SUBDATE"
    ) && let FunctionArguments::List(list) = &func.args
        && list.args.len() == 2
        && let FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Interval(iv))) = &list.args[1]
    {
        let expr = lower_function_arg(&list.args[0], ctx)?;
        let (value, unit) = lower_interval_parts(iv, ctx)?;
        let fname = if upper == "ADDDATE" {
            "DATE_ADD"
        } else if upper == "SUBDATE" {
            "DATE_SUB"
        } else {
            upper.as_str()
        };
        return Ok(ExprNode::Func(FuncCallExpr {
            name: fname.to_string(),
            args: vec![
                expr,
                value,
                ExprNode::Value(ValueExpr {
                    datum: Datum::Bytes(unit.into_bytes()),
                }),
            ],
            distinct: false,
            order_by: Vec::new(),
            separator: None,
        }));
    }
    let distinct = match &func.args {
        FunctionArguments::List(list) => {
            matches!(list.duplicate_treatment, Some(DuplicateTreatment::Distinct))
        }
        _ => false,
    };
    // `GROUP_CONCAT(x [ORDER BY …] [SEPARATOR 's'])`: the argument-list clauses
    // are not ordinary arguments, so lift them onto the call.
    let mut order_by: Vec<(ExprNode, bool)> = Vec::new();
    let mut separator: Option<String> = None;
    if let FunctionArguments::List(list) = &func.args {
        for clause in &list.clauses {
            match clause {
                FunctionArgumentClause::OrderBy(items) => {
                    for item in items {
                        let desc = matches!(item.options.sort, Some(OrderBySort::Desc));
                        order_by.push((lower_expr(&item.expr, ctx)?, desc));
                    }
                }
                FunctionArgumentClause::Separator(value) => {
                    if let Value::SingleQuotedString(s) = &value.value {
                        separator = Some(s.clone());
                    }
                }
                _ => {}
            }
        }
    }
    let mut args = match &func.args {
        FunctionArguments::List(list) => list
            .args
            .iter()
            .map(|x| lower_function_arg(x, ctx))
            .collect::<Result<Vec<_>>>()?,
        FunctionArguments::None => Vec::new(),
        FunctionArguments::Subquery(_) => {
            return Err(Error::unsupported("function subquery argument"));
        }
    };
    // TIMESTAMPADD/TIMESTAMPDIFF: unit keyword lowers as Column → Bytes.
    if matches!(upper.as_str(), "TIMESTAMPADD" | "TIMESTAMPDIFF")
        && let Some(ExprNode::Column(c)) = args.first()
    {
        // TiDB normalizes the unit keyword to uppercase in the AST.
        let unit = c.name.to_ascii_uppercase();
        args[0] = ExprNode::Value(ValueExpr {
            datum: Datum::Bytes(unit.into_bytes()),
        });
    }
    // `GROUP_CONCAT(… ORDER BY 1)`: an integer literal is the ordinal of the
    // argument list, not a constant sort key.
    if upper == "GROUP_CONCAT" && !order_by.is_empty() {
        order_by = order_by
            .into_iter()
            .map(|(key, desc)| {
                let ordinal = match &key {
                    ExprNode::Value(v) => match &v.datum {
                        Datum::I64(n) if *n >= 1 => Some(*n as usize),
                        Datum::U64(n) if *n >= 1 => Some(*n as usize),
                        _ => None,
                    },
                    _ => None,
                };
                match ordinal {
                    Some(n) if n <= args.len() => (args[n - 1].clone(), desc),
                    _ => (key, desc),
                }
            })
            .collect();
    }
    // `CHARSET(expr)` marker from `rewrite_charset_function`.
    let name = if name.eq_ignore_ascii_case(internal::CHARSET_FN) {
        "charset".to_string()
    } else if name.eq_ignore_ascii_case(internal::INTERVAL_FN) {
        "interval".to_string()
    } else {
        name
    };
    // TiDB opcode.Not2 (`!`): rewritten as `__sealdb_bang(expr)`.
    if name.eq_ignore_ascii_case(internal::BANG) {
        if args.len() != 1 {
            return Err(Error::unsupported("bang unary arity"));
        }
        return Ok(ExprNode::Unary(UnaryOpExpr {
            op: Op::Not2,
            expr: Box::new(args.into_iter().next().unwrap()),
        }));
    }
    // `CAST(x AS CHAR CHARSET cs)` — sqlparser has no charset clause there, so
    // `rewrite_mysql_cast_charset` turns it into this marker call.
    if name.eq_ignore_ascii_case(internal::CAST_CHARSET) && args.len() == 2 {
        let mut it = args.into_iter();
        let expr = it.next().unwrap();
        let charset = match it.next() {
            Some(ExprNode::Value(v)) => match v.datum {
                Datum::Bytes(b) => String::from_utf8_lossy(&b).into_owned(),
                _ => return Err(Error::unsupported("cast charset argument")),
            },
            _ => return Err(Error::unsupported("cast charset argument")),
        };
        let target = if let Some(base) = charset.strip_suffix(" array") {
            format!("char charset {base} array")
        } else {
            format!("char charset {charset}")
        };
        return Ok(ExprNode::Cast(FuncCastExpr {
            expr: Box::new(expr),
            target,
            json: false,
        }));
    }
    // `CHAR(expr USING cs)` — `rewrite_char_using_charset` turns it into this
    // marker call carrying the expression and the charset name.
    if name.eq_ignore_ascii_case(internal::CHAR_USING_MARKER) && args.len() >= 2 {
        let mut args = args;
        let charset = match args.pop() {
            Some(ExprNode::Value(v)) => match v.datum {
                Datum::Bytes(b) => String::from_utf8_lossy(&b).into_owned(),
                _ => return Err(Error::unsupported("char using argument")),
            },
            _ => return Err(Error::unsupported("char using argument")),
        };
        if !crate::charset::is_supported_charset(&charset) {
            return Err(Error::new(
                ERR_UNKNOWN_CHARACTER_SET,
                format!("Unknown character set: '{charset}'"),
            ));
        }
        args.push(ExprNode::Value(ValueExpr {
            datum: Datum::Bytes(charset.into_bytes()),
        }));
        return Ok(ExprNode::Func(FuncCallExpr {
            name: internal::CHAR_USING.to_string(),
            args,
            distinct: false,
            order_by: Vec::new(),
            separator: None,
        }));
    }
    if name.eq_ignore_ascii_case("NAME_CONST") {
        if args.len() != 2 {
            return Err(Error::new(
                sealdb_errno::ERR_WRONG_PARAMCOUNT_TO_NATIVE_FCT,
                "Incorrect parameter count in the call to native function 'name_const'",
            ));
        }
        let first_ok = matches!(
            &args[0],
            ExprNode::Value(ValueExpr {
                datum: Datum::Bytes(_) | Datum::Enum(_)
            })
        );
        let second_ok = matches!(&args[1], ExprNode::Value(_))
            || matches!(
                &args[1],
                ExprNode::Unary(u)
                    if matches!(u.expr.as_ref(), ExprNode::Value(_))
                        && matches!(u.op, Op::Plus | Op::UnaryMinus | Op::Minus)
            );
        if !first_ok || !second_ok {
            return Err(Error::new(
                sealdb_errno::ERR_WRONG_ARGUMENTS,
                "Incorrect arguments to NAME_CONST",
            ));
        }
    }
    let args = if name.eq_ignore_ascii_case("COUNT")
        && matches!(
            args.as_slice(),
            [ExprNode::Value(v)] if matches!(&v.datum, Datum::Bytes(b) if b == b"*")
        ) {
        Vec::new()
    } else {
        args
    };
    // A leftover internal marker name here was not produced by a rewrite (all
    // marker forms above returned or were renamed): reject it like any other
    // unknown function instead of leaking it to the evaluator.
    if internal::is_reserved_internal_function(&name) {
        return Err(unknown_function_error(&name));
    }
    Ok(ExprNode::Func(FuncCallExpr {
        name,
        args,
        distinct,
        order_by,
        separator,
    }))
}

fn lower_window_func(func: &Function, over: &WindowType, ctx: &ParseContext) -> Result<ExprNode> {
    let ignore_nulls = window_ignore_nulls(func);
    let name = func.name.to_string();
    match name.to_ascii_uppercase().as_str() {
        "ROW_NUMBER" | "RANK" | "DENSE_RANK" | "COUNT" | "SUM" | "AVG" | "MIN" | "MAX" | "LAG"
        | "LEAD" | "FIRST_VALUE" | "LAST_VALUE" | "NTH_VALUE" | "NTILE" | "VAR_POP"
        | "VAR_SAMP" | "VARIANCE" | "STD" | "STDDEV" | "STDDEV_POP" | "STDDEV_SAMP" => {}
        other => return Err(Error::unsupported(format!("window function {other}"))),
    }
    let args = match &func.args {
        FunctionArguments::List(list) => list
            .args
            .iter()
            .map(|arg| match arg {
                FunctionArg::Unnamed(FunctionArgExpr::Expr(expr))
                | FunctionArg::Named {
                    arg: FunctionArgExpr::Expr(expr),
                    ..
                } => lower_expr(expr, ctx),
                FunctionArg::Unnamed(FunctionArgExpr::Wildcard)
                | FunctionArg::Unnamed(FunctionArgExpr::WildcardWithOptions(_)) => {
                    Ok(ExprNode::Value(ValueExpr {
                        datum: Datum::Bytes(b"*".to_vec()),
                    }))
                }
                _ => Err(Error::unsupported("window function argument form")),
            })
            .collect::<Result<Vec<_>>>()?,
        FunctionArguments::None => Vec::new(),
        FunctionArguments::Subquery(_) => {
            return Err(Error::unsupported("window function subquery argument"));
        }
    };
    let args = if name.eq_ignore_ascii_case("COUNT")
        && matches!(
            args.as_slice(),
            [ExprNode::Value(v)] if matches!(&v.datum, Datum::Bytes(b) if b == b"*")
        ) {
        Vec::new()
    } else {
        args
    };
    let (window_ref, spec) = match over {
        WindowType::NamedWindow(ident) => (Some(ident.value.clone()), WindowSpec::default()),
        WindowType::WindowSpec(spec) => (
            spec.window_name.as_ref().map(|ident| ident.value.clone()),
            lower_over_spec(spec, ctx)?,
        ),
    };
    Ok(ExprNode::Window(WindowFuncExpr {
        name,
        args,
        spec,
        window_ref,
        ignore_nulls,
    }))
}

fn window_ignore_nulls(func: &Function) -> bool {
    let mut ignore = matches!(func.null_treatment, Some(NullTreatment::IgnoreNulls));
    if let FunctionArguments::List(list) = &func.args {
        for clause in &list.clauses {
            if let FunctionArgumentClause::IgnoreOrRespectNulls(treatment) = clause {
                ignore = matches!(treatment, NullTreatment::IgnoreNulls);
            }
        }
    }
    ignore
}

fn lower_over_spec(spec: &sqlparser::ast::WindowSpec, ctx: &ParseContext) -> Result<WindowSpec> {
    Ok(WindowSpec {
        partition_by: spec
            .partition_by
            .iter()
            .map(|x| lower_expr(x, ctx))
            .collect::<Result<Vec<_>>>()?,
        order_by: lower_order_by_exprs(&spec.order_by, ctx)?,
        frame: spec
            .window_frame
            .as_ref()
            .map(|x| lower_window_frame(x, ctx))
            .transpose()?,
    })
}

/// Lower `WINDOW w AS (...)` definitions in SELECT order.
fn lower_named_windows(
    defs: &[NamedWindowDefinition],
    ctx: &ParseContext,
) -> Result<Vec<(String, WindowSpec)>> {
    let mut windows: Vec<(String, WindowSpec)> = Vec::new();
    for NamedWindowDefinition(name, expr) in defs {
        let spec = match expr {
            NamedWindowExpr::WindowSpec(spec) => lower_over_spec(spec, ctx)?,
            NamedWindowExpr::NamedWindow(other) => windows
                .iter()
                .find(|(existing, _)| existing.eq_ignore_ascii_case(&other.value))
                .map(|(_, spec)| spec.clone())
                .ok_or_else(|| {
                    Error::new(
                        3579,
                        format!("Window name '{}' is not defined.", other.value),
                    )
                })?,
        };
        if windows
            .iter()
            .any(|(existing, _)| existing.eq_ignore_ascii_case(&name.value))
        {
            return Err(Error::unsupported("duplicate named window"));
        }
        windows.push((name.value.clone(), spec));
    }
    Ok(windows)
}

fn resolve_named_window(expr: &mut ExprNode, windows: &[(String, WindowSpec)]) -> Result<()> {
    let ExprNode::Window(window) = expr else {
        return Ok(());
    };
    let Some(name) = window.window_ref.take() else {
        return Ok(());
    };
    let Some((_, base)) = windows
        .iter()
        .find(|(existing, _)| existing.eq_ignore_ascii_case(&name))
    else {
        return Err(Error::new(
            3579,
            format!("Window name '{name}' is not defined."),
        ));
    };
    window.spec = merge_window_spec(base, &window.spec)?;
    Ok(())
}

fn merge_window_spec(base: &WindowSpec, extra: &WindowSpec) -> Result<WindowSpec> {
    let mut out = base.clone();
    if !extra.partition_by.is_empty() {
        if !out.partition_by.is_empty() {
            return Err(Error::unsupported("cannot override PARTITION BY"));
        }
        out.partition_by = extra.partition_by.clone();
    }
    if !extra.order_by.is_empty() {
        if !out.order_by.is_empty() {
            return Err(Error::unsupported("cannot override ORDER BY"));
        }
        out.order_by = extra.order_by.clone();
    }
    if extra.frame.is_some() {
        if out.frame.is_some() {
            return Err(Error::unsupported("cannot override frame"));
        }
        out.frame = extra.frame.clone();
    }
    Ok(out)
}

/// Lower `ROWS|RANGE|GROUPS BETWEEN start AND end`. RANGE offsets stay
/// unsupported (value-based); GROUPS offsets count peer groups.
fn lower_window_frame(
    frame: &sqlparser::ast::WindowFrame,
    ctx: &ParseContext,
) -> Result<WindowFrameSpec> {
    let units = match frame.units {
        SqlWindowFrameUnits::Rows => WindowFrameUnits::Rows,
        SqlWindowFrameUnits::Range => WindowFrameUnits::Range,
        SqlWindowFrameUnits::Groups => WindowFrameUnits::Groups,
    };
    let start = lower_frame_bound(&frame.start_bound, ctx)?;
    let end = match &frame.end_bound {
        Some(bound) => lower_frame_bound(bound, ctx)?,
        None => WindowFrameBound::CurrentRow,
    };
    Ok(WindowFrameSpec { units, start, end })
}

fn lower_frame_bound(bound: &SqlWindowFrameBound, ctx: &ParseContext) -> Result<WindowFrameBound> {
    match bound {
        SqlWindowFrameBound::CurrentRow => Ok(WindowFrameBound::CurrentRow),
        SqlWindowFrameBound::Preceding(None) => Ok(WindowFrameBound::UnboundedPreceding),
        SqlWindowFrameBound::Following(None) => Ok(WindowFrameBound::UnboundedFollowing),
        SqlWindowFrameBound::Preceding(Some(expr)) => lower_frame_offset(expr, true, ctx),
        SqlWindowFrameBound::Following(Some(expr)) => lower_frame_offset(expr, false, ctx),
    }
}

fn lower_frame_offset(
    expr: &Expr,
    preceding: bool,
    ctx: &ParseContext,
) -> Result<WindowFrameBound> {
    // INTERVAL '2:30' MINUTE_SECOND
    if let Expr::Interval(iv) = expr {
        // Composite units were rewritten to
        // `__sealdb_interval_composite(<value>, 'MINUTE_SECOND') MICROSECOND`.
        if let Expr::Function(f) = iv.value.as_ref()
            && f.name
                .to_string()
                .eq_ignore_ascii_case(internal::INTERVAL_COMPOSITE)
            && let FunctionArguments::List(list) = &f.args
            && let [
                FunctionArg::Unnamed(FunctionArgExpr::Expr(first)),
                FunctionArg::Unnamed(FunctionArgExpr::Expr(second)),
            ] = list.args.as_slice()
        {
            let quoted = |expr: &Expr| -> String {
                match expr {
                    Expr::Value(v) => match &v.value {
                        Value::SingleQuotedString(s) | Value::DoubleQuotedString(s) => {
                            format!("\"{s}\"")
                        }
                        other => format!("\"{other}\""),
                    },
                    other => format!("\"{other}\""),
                }
            };
            return Ok(if preceding {
                WindowFrameBound::IntervalPreceding {
                    value: quoted(first),
                    unit: quoted(second),
                }
            } else {
                WindowFrameBound::IntervalFollowing {
                    value: quoted(first),
                    unit: quoted(second),
                }
            });
        }
        let raw = match iv.value.as_ref() {
            Expr::Value(v) => match &v.value {
                Value::SingleQuotedString(s) | Value::DoubleQuotedString(s) => s.clone(),
                other => format!("{other:?}"),
            },
            other => format!("{other:?}"),
        };
        // Recover `INTERVAL '2:30' MINUTE_SECOND` from SEALDB_MS rewrite.
        let (value, unit) = if let Some(rest) = raw.strip_prefix("SEALDB_MS:") {
            (format!("\"{rest}\""), "\"MINUTE_SECOND\"".to_string())
        } else {
            let unit = format!("{:?}", iv.leading_field).to_ascii_uppercase();
            let unit = match unit.as_str() {
                "MINUTE" => "\"MINUTE\"".into(),
                "SECOND" => "\"SECOND\"".into(),
                other => format!("\"{}\"", other.trim_matches('"')),
            };
            (format!("\"{raw}\""), unit)
        };
        return Ok(if preceding {
            WindowFrameBound::IntervalPreceding { value, unit }
        } else {
            WindowFrameBound::IntervalFollowing { value, unit }
        });
    }
    match lower_expr(expr, ctx)? {
        ExprNode::Value(ValueExpr {
            datum: Datum::I64(n),
        }) if n >= 0 => Ok(if preceding {
            WindowFrameBound::Preceding(n as u64)
        } else {
            WindowFrameBound::Following(n as u64)
        }),
        ExprNode::Value(ValueExpr {
            datum: Datum::U64(n),
        }) => Ok(if preceding {
            WindowFrameBound::Preceding(n)
        } else {
            WindowFrameBound::Following(n)
        }),
        ExprNode::Value(ValueExpr {
            datum: Datum::Decimal(d),
        }) => {
            let n = d.to_f64().unwrap_or(0.0).max(0.0) as u64;
            Ok(if preceding {
                WindowFrameBound::Preceding(n)
            } else {
                WindowFrameBound::Following(n)
            })
        }
        ExprNode::Value(ValueExpr {
            datum: Datum::F64(f),
        }) if f >= 0.0 => {
            let n = f as u64;
            Ok(if preceding {
                WindowFrameBound::Preceding(n)
            } else {
                WindowFrameBound::Following(n)
            })
        }
        other => Err(Error::unsupported(format!("frame offset {other:?}"))),
    }
}

fn lower_order_by_exprs(items: &[OrderByExpr], ctx: &ParseContext) -> Result<Vec<ByItem>> {
    items
        .iter()
        .map(|item| {
            Ok(ByItem {
                expr: lower_expr(&item.expr, ctx)?,
                desc: matches!(item.options.sort, Some(OrderBySort::Desc)),
                reorder: false,
            })
        })
        .collect()
}

fn lower_value_from_expr(expr: &Expr) -> Result<Datum> {
    match expr {
        Expr::Value(v) => lower_value(&v.value),
        other => Err(Error::unsupported(format!("prefixed literal {other}"))),
    }
}

fn lower_value(value: &Value) -> Result<Datum> {
    match value {
        Value::Number(n, _) => {
            // TiDB accepts scientific notation (`1e23`) as float; sqlparser keeps the
            // token text so we must not force i64 when `e`/`E` is present.
            // Integers wider than i64 become u64 then Decimal (precise_types).
            if n.contains('e') || n.contains('E') {
                let parsed = n
                    .parse::<f64>()
                    .map_err(|e| Error::new(ERR_PARSE_ERROR, e.to_string()))?;
                if parsed.is_infinite() {
                    return Err(Error::new(
                        ERR_ILLEGAL_VALUE_FOR_TYPE,
                        format!("Illegal double '{n}' value found during parsing"),
                    ));
                }
                Ok(Datum::F64(parsed))
            } else if n.contains('.') {
                // TiDB lexes `D1.D2` without an exponent as a decimal literal
                // (`decLit`), so the value stays exact: `0.5999991229316 *
                // 0.918755041726043` keeps 17 digits instead of the double's
                // binary rounding.
                sealdb_types::MyDecimal::parse(n)
                    .map(|d| {
                        // TiDB's MyDecimal buffer holds 81 digits in 9 base-1e9
                        // words: the integer part occupies whole words (at
                        // least one), so a decimal literal keeps at most 72
                        // fractional digits and rounds the rest.
                        let int_words = d.integer_digits().max(1).div_ceil(9);
                        let max_scale = 81usize.saturating_sub(int_words * 9);
                        if d.frac_digits() > max_scale as i32 {
                            Datum::Decimal(
                                d.with_frac(max_scale as i32)
                                    .with_display_scale(max_scale as i32),
                            )
                        } else {
                            Datum::Decimal(d)
                        }
                    })
                    .map_err(|e| Error::new(ERR_PARSE_ERROR, e.to_string()))
            } else if let Ok(v) = n.parse::<i64>() {
                Ok(Datum::I64(v))
            } else if let Ok(v) = n.parse::<u64>() {
                Ok(Datum::U64(v))
            } else {
                sealdb_types::MyDecimal::parse(n)
                    .map(Datum::Decimal)
                    .map_err(|e| Error::new(ERR_PARSE_ERROR, e.to_string()))
            }
        }
        Value::SingleQuotedString(s) | Value::DoubleQuotedString(s) => {
            Ok(Datum::Bytes(s.as_bytes().to_vec()))
        }
        // MySQL `0x39` / `x'39'`: hex literal. TiDB builds it as a binary
        // literal datum (`types.NewBinaryLiteralDatum`), so numeric contexts
        // see the raw value (0x39 → 57) while string comparisons use the
        // decoded bytes ("9").
        Value::HexStringLiteral(hex) => Ok(Datum::Bit(decode_hex_literal(hex)?)),
        // MySQL `b'0101'` / `B"0101"`: bit-value literal. TiDB keeps it as a
        // binary string (`types.NewBinaryLiteralDatum`), so a comparison with
        // a string column stays a string comparison.
        Value::SingleQuotedByteStringLiteral(bits) | Value::DoubleQuotedByteStringLiteral(bits) => {
            Ok(Datum::Bit(bit_literal_bytes(bits)?))
        }
        Value::Boolean(b) => Ok(Datum::Bool(*b)),
        // MySQL `N'…'` / `n'…'` national string literal: TiDB decodes it as a
        // plain string literal (`utf8mb3`, converted to the connection charset).
        Value::NationalStringLiteral(s) => Ok(Datum::Bytes(s.as_bytes().to_vec())),
        Value::Null => Ok(Datum::Null),
        other => Err(Error::unsupported(format!("literal {other}"))),
    }
}

/// Decode `b'0101'` bit-value digits into the minimal big-endian byte string
/// TiDB stores (at least one byte; `b'00'` is a single `0x00` byte).
fn bit_literal_bytes(bits: &str) -> Result<Vec<u8>> {
    // `b''` is the empty binary string (TiDB `NewBinaryLiteralDatum`); only a
    // written zero digit (`b'0'`) is one NUL byte.
    if bits.is_empty() {
        return Ok(Vec::new());
    }
    let digits = bits;
    let value = u64::from_str_radix(digits, 2)
        .map_err(|_| Error::new(ERR_PARSE_ERROR, format!("invalid bit literal b'{bits}'")))?;
    let bytes = value.to_be_bytes();
    let first = bytes
        .iter()
        .position(|b| *b != 0)
        .unwrap_or(bytes.len() - 1);
    Ok(bytes[first..].to_vec())
}

/// Decode `X'ABCD'` / `0xABCD` hex digits into raw bytes (TiDB binary literal).
///
/// MySQL accepts an odd digit count and reads it as if the value were padded
/// with a leading zero (`0x2` is `0x02`), so `concat_ws(0x2, …)` works.
fn decode_hex_literal(hex: &str) -> Result<Vec<u8>> {
    let padded;
    let h = if hex.len().is_multiple_of(2) {
        hex.as_bytes()
    } else {
        padded = format!("0{hex}");
        padded.as_bytes()
    };
    let mut out = Vec::with_capacity(h.len() / 2);
    let nibble = |c: u8| -> Result<u8> {
        match c {
            b'0'..=b'9' => Ok(c - b'0'),
            b'a'..=b'f' => Ok(c - b'a' + 10),
            b'A'..=b'F' => Ok(c - b'A' + 10),
            _ => Err(Error::new(
                ERR_PARSE_ERROR,
                format!("Incorrect hex literal: {hex}"),
            )),
        }
    };
    for i in (0..h.len()).step_by(2) {
        out.push((nibble(h[i])? << 4) | nibble(h[i + 1])?);
    }
    Ok(out)
}

/// Lower `left op ANY|ALL (subquery)`.
/// `= ANY`/`= SOME` become `IN`; `<> ALL` becomes `NOT IN`; other ops keep
/// `QuantifiedCmp` and run through NestedLoopApply.
fn lower_quantified_cmp(
    left: &Expr,
    compare_op: &BinaryOperator,
    right: &Expr,
    all: bool,
    ctx: &ParseContext,
) -> Result<ExprNode> {
    let query = match right {
        Expr::Subquery(subquery) => lower_result_set(subquery, ctx)?,
        other => {
            return Err(Error::unsupported(format!(
                "quantified comparison of {other}"
            )));
        }
    };
    let expr = lower_expr(left, ctx)?;
    let op = lower_binary_op(compare_op)?;
    match (all, op) {
        (false, Op::Eq) => Ok(ExprNode::InSubquery(InSubqueryExpr {
            expr: Box::new(expr),
            not: false,
            query: Box::new(query),
            all_ne: false,
        })),
        // Keep TiDB's quantified form: `x != ALL (subq)` is planned as a
        // left-outer-semi join, unlike `x NOT IN (subq)` (anti semi join).
        (true, Op::Ne) => Ok(ExprNode::InSubquery(InSubqueryExpr {
            expr: Box::new(expr),
            not: true,
            query: Box::new(query),
            all_ne: true,
        })),
        (_, Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge) => {
            Ok(ExprNode::QuantifiedCmp(QuantifiedCmpExpr {
                expr: Box::new(expr),
                op,
                all,
                query: Box::new(query),
            }))
        }
        _ => Err(Error::unsupported(format!(
            "quantified operator {}",
            op.restore()
        ))),
    }
}

fn lower_binary_op(op: &BinaryOperator) -> Result<Op> {
    Ok(match op {
        BinaryOperator::Plus => Op::Plus,
        BinaryOperator::Minus => Op::Minus,
        BinaryOperator::Multiply => Op::Mul,
        BinaryOperator::Divide => Op::Div,
        BinaryOperator::MyIntegerDivide => Op::IntDiv,
        BinaryOperator::Modulo => Op::Mod,
        BinaryOperator::Eq => Op::Eq,
        BinaryOperator::Spaceship => Op::NullSafeEq,
        BinaryOperator::NotEq => Op::Ne,
        BinaryOperator::Lt => Op::Lt,
        BinaryOperator::LtEq => Op::Le,
        BinaryOperator::Gt => Op::Gt,
        BinaryOperator::GtEq => Op::Ge,
        BinaryOperator::And => Op::LogicAnd,
        BinaryOperator::Or => Op::LogicOr,
        BinaryOperator::Xor => Op::LogicXor,
        BinaryOperator::PGBitwiseShiftLeft => Op::LeftShift,
        BinaryOperator::PGBitwiseShiftRight => Op::RightShift,
        BinaryOperator::BitwiseAnd => Op::BitAnd,
        BinaryOperator::BitwiseOr => Op::BitOr,
        BinaryOperator::BitwiseXor => Op::BitXor,
        // MySQL/TiDB default (no PIPES_AS_CONCAT): `||` is logical OR.
        // sqlparser exposes it as StringConcat; concat mode is a later sql_mode gap.
        BinaryOperator::StringConcat => Op::LogicOr,
        // MySQL `&&` → logical AND (sqlparser tokenizes as PGOverlap).
        BinaryOperator::PGOverlap => Op::LogicAnd,
        _ => return Err(Error::unsupported(format!("operator {op}"))),
    })
}

fn lower_unary_op(op: &UnaryOperator) -> Result<Op> {
    Ok(match op {
        UnaryOperator::Plus => Op::Plus,
        UnaryOperator::Minus => Op::UnaryMinus,
        UnaryOperator::Not => Op::Not,
        UnaryOperator::BitwiseNot => Op::BitNeg,
        _ => return Err(Error::unsupported(format!("unary operator {op}"))),
    })
}

fn lower_create_index(
    create: &sqlparser::ast::CreateIndex,
    ctx: &ParseContext,
) -> Result<Statement> {
    // Completeness wave / not this feature: USING, invisible.
    if create.using.is_some()
        || !create.include.is_empty()
        || !create.with.is_empty()
        || create.concurrently
    {
        return Err(Error::unsupported("CREATE INDEX option"));
    }
    for opt in &create.alter_options {
        match opt {
            AlterTableOperation::Algorithm { .. } | AlterTableOperation::Lock { .. } => {}
            other => return Err(Error::unsupported(format!("CREATE INDEX option {other}"))),
        }
    }
    let columns = create
        .columns
        .iter()
        .map(|x| index_part(x, ctx))
        .collect::<Result<Vec<_>>>()?;
    if columns.is_empty() {
        return Err(Error::unsupported("CREATE INDEX without columns"));
    }
    let name = match &create.name {
        Some(name) => object_name_last(name)?,
        // MySQL/TiDB: unnamed index → first column name, or
        // `expression_index` when the first key part is an expression.
        None => default_index_name(&columns),
    };
    Ok(Statement::CreateIndex(CreateIndexStmt {
        if_not_exists: create.if_not_exists,
        table: object_table_name(&create.table_name)?,
        name,
        columns,
        unique: create.unique,
        comment: index_def_comment(&create.index_options),
        global: index_def_global(&create.index_options),
        invisible: index_def_invisible(&create.index_options),
        where_clause: create
            .predicate
            .as_ref()
            .map(|expr| partial_index_predicate_text(&expr.to_string())),
        hypo: index_def_hypo(&create.index_options),
    }))
}

fn lower_rename_tables(renames: &[SqlRenameTable]) -> Result<Statement> {
    let mut pairs = Vec::with_capacity(renames.len());
    for rename in renames {
        pairs.push((
            object_table_name(&rename.old_name)?,
            object_table_name(&rename.new_name)?,
        ));
    }
    let first = pairs
        .first()
        .expect("RENAME TABLE always names at least one pair");
    Ok(Statement::AlterTable(AlterTableStmt {
        table: first.0.clone(),
        specs: vec![AlterTableSpec::RenameTables(pairs)],
        from_rename_table: true,
    }))
}

fn lower_column_position(pos: &Option<MySQLColumnPosition>) -> ColumnPosition {
    match pos {
        None => ColumnPosition::None,
        Some(MySQLColumnPosition::First) => ColumnPosition::First,
        Some(MySQLColumnPosition::After(ident)) => ColumnPosition::After(ident.value.clone()),
    }
}

fn lower_alter_table(alter: &sqlparser::ast::AlterTable, ctx: &ParseContext) -> Result<Statement> {
    // Completeness wave / not this feature: generated columns, partitions
    // beyond ADD/DROP COLUMN|INDEX.
    if alter.if_exists || alter.only || alter.location.is_some() || alter.on_cluster.is_some() {
        return Err(Error::unsupported("ALTER TABLE option"));
    }
    if alter.operations.is_empty() {
        return Err(Error::unsupported("ALTER TABLE without operation"));
    }
    let specs = alter
        .operations
        .iter()
        .map(|x| lower_alter_spec(x, ctx))
        .collect::<Result<Vec<_>>>()?;
    Ok(Statement::AlterTable(AlterTableStmt {
        table: object_table_name(&alter.name)?,
        specs,
        from_rename_table: false,
    }))
}

fn lower_alter_spec(op: &AlterTableOperation, ctx: &ParseContext) -> Result<AlterTableSpec> {
    match op {
        AlterTableOperation::AddColumn {
            if_not_exists,
            column_def,
            column_position,
            ..
        } => {
            let mut name = column_def.name.value.clone();
            let mut if_not_exists = *if_not_exists;
            if let Some(stripped) = name.strip_prefix(ADD_COLUMN_IF_NOT_EXISTS_MARKER) {
                name = stripped.to_string();
                if_not_exists = true;
            }
            let default = lower_add_column_default(&name, &column_def.options, ctx)?;
            Ok(AlterTableSpec::AddColumn {
                if_not_exists,
                column: ColumnDef {
                    name,
                    type_name: column_def.data_type.to_string(),
                    default,
                    generated: lower_generated_column(&column_def.options, ctx)?,
                    auto_increment: lower_auto_increment(&column_def.options),
                    auto_random: lower_auto_random(&column_def.options),
                    auto_random_range: lower_auto_random_range(&column_def.options),
                    not_null: lower_not_null(&column_def.options),
                    explicit_null: column_def
                        .options
                        .iter()
                        .any(|opt| matches!(opt.option, sqlparser::ast::ColumnOption::Null)),
                    inline_primary_key: column_def.options.iter().any(|opt| {
                        matches!(opt.option, sqlparser::ast::ColumnOption::PrimaryKey(_))
                    }),
                    on_update: lower_column_on_update(&column_def.options),
                    charset: lower_column_charset(&column_def.options),
                    collate: lower_column_collate(&column_def.options),
                    comment: lower_column_comment(&column_def.options),
                    zerofill: lower_column_zerofill(&column_def.options),
                    binary_attr: lower_column_binary_attr(&column_def.options),
                },
                position: lower_column_position(column_position),
            })
        }
        AlterTableOperation::DropColumn {
            column_names,
            if_exists,
            ..
        } => {
            if column_names.len() != 1 {
                return Err(Error::unsupported("ALTER TABLE DROP multiple columns"));
            }
            Ok(AlterTableSpec::DropColumn {
                if_exists: *if_exists,
                name: column_names[0].value.clone(),
            })
        }
        AlterTableOperation::DropPrimaryKey { drop_behavior } => {
            if drop_behavior.is_some() {
                return Err(Error::unsupported("DROP PRIMARY KEY drop behavior"));
            }
            Ok(AlterTableSpec::DropIndex {
                if_exists: false,
                name: "PRIMARY".to_string(),
            })
        }
        AlterTableOperation::DropIndex { name } => Ok(AlterTableSpec::DropIndex {
            if_exists: false,
            name: name.value.clone(),
        }),
        AlterTableOperation::DropForeignKey {
            name,
            drop_behavior,
        } => {
            if drop_behavior.is_some() {
                return Err(Error::unsupported("DROP FOREIGN KEY drop behavior"));
            }
            Ok(AlterTableSpec::DropForeignKey {
                name: name.value.clone(),
            })
        }
        AlterTableOperation::ChangeColumn {
            old_name,
            new_name,
            data_type,
            options,
            column_position,
        } => {
            let has_other_options = options.iter().any(|opt| match opt {
                sqlparser::ast::ColumnOption::Default(_) => false,
                sqlparser::ast::ColumnOption::Generated { .. } => false,
                sqlparser::ast::ColumnOption::NotNull | sqlparser::ast::ColumnOption::Null => false,
                sqlparser::ast::ColumnOption::CharacterSet(_)
                | sqlparser::ast::ColumnOption::Collation(_) => false,
                // COMMENT and the AUTO_RANDOM marker are accepted options.
                sqlparser::ast::ColumnOption::Comment(_) => false,
                _ => true,
            });
            if column_options_set_auto_increment(options) {
                // TiDB validates the DEFAULT before the AUTO_INCREMENT change,
                // so `… auto_increment default 3` is 1067, not 8200.
                if options
                    .iter()
                    .any(|opt| matches!(opt, sqlparser::ast::ColumnOption::Default(_)))
                {
                    return Err(Error::new(
                        ERR_INVALID_DEFAULT,
                        format!("Invalid default value for '{}'", old_name.value),
                    ));
                }
                return Err(Error::new(
                    ERR_UNSUPPORTED_DDL_OPERATION,
                    "Unsupported modify column: can't set auto_increment",
                ));
            }
            if has_other_options {
                return Err(Error::unsupported("CHANGE COLUMN option"));
            }
            Ok(AlterTableSpec::ChangeColumn {
                old_name: old_name.value.clone(),
                new_name: new_name.value.clone(),
                type_name: data_type.to_string(),
                default: lower_column_option_default(&new_name.value, options, ctx)?,
                generated: lower_column_option_generated(options, ctx)?,
                auto_random: lower_column_option_auto_random(options),
                auto_random_range: lower_column_option_auto_random_range(options),
                not_null: lower_not_null_option(options),
                charset: lower_column_option_charset(options),
                collate: lower_column_option_collate(options),
                comment: lower_column_option_comment(options),
                zerofill: lower_column_option_zerofill(options),
                binary_attr: lower_column_option_binary_attr(options),
                position: lower_column_position(column_position),
            })
        }
        AlterTableOperation::ModifyColumn {
            col_name,
            data_type,
            options,
            column_position,
        } => {
            // `MODIFY COLUMN … AUTO_RANDOM` only reassigns shard bits; the
            // storage layer allocates ids the same way, so accept and move on.
            let has_other_options = options.iter().any(|opt| match opt {
                sqlparser::ast::ColumnOption::Default(_) => false,
                sqlparser::ast::ColumnOption::Generated { .. } => false,
                sqlparser::ast::ColumnOption::NotNull | sqlparser::ast::ColumnOption::Null => false,
                sqlparser::ast::ColumnOption::CharacterSet(_)
                | sqlparser::ast::ColumnOption::Collation(_) => false,
                // COMMENT and the AUTO_RANDOM marker are accepted options.
                sqlparser::ast::ColumnOption::Comment(_) => false,
                _ => true,
            });
            if column_options_set_auto_increment(options) {
                // TiDB validates the DEFAULT before the AUTO_INCREMENT change,
                // so `… auto_increment default 3` is 1067, not 8200.
                if options
                    .iter()
                    .any(|opt| matches!(opt, sqlparser::ast::ColumnOption::Default(_)))
                {
                    return Err(Error::new(
                        ERR_INVALID_DEFAULT,
                        format!("Invalid default value for '{}'", col_name.value),
                    ));
                }
                return Err(Error::new(
                    ERR_UNSUPPORTED_DDL_OPERATION,
                    "Unsupported modify column: can't set auto_increment",
                ));
            }
            if has_other_options {
                // TiDB rejects an inline key change on MODIFY (8200).
                if options
                    .iter()
                    .any(|opt| matches!(opt, sqlparser::ast::ColumnOption::PrimaryKey(_)))
                {
                    return Err(Error::new(
                        ERR_UNSUPPORTED_DDL_OPERATION,
                        "can't change column constraint (PRIMARY KEY)",
                    ));
                }
                return Err(Error::unsupported("MODIFY COLUMN option"));
            }
            Ok(AlterTableSpec::ModifyColumn {
                name: col_name.value.clone(),
                type_name: data_type.to_string(),
                default: lower_column_option_default(&col_name.value, options, ctx)?,
                generated: lower_column_option_generated(options, ctx)?,
                auto_random: lower_column_option_auto_random(options),
                auto_random_range: lower_column_option_auto_random_range(options),
                not_null: lower_not_null_option(options),
                charset: lower_column_option_charset(options),
                collate: lower_column_option_collate(options),
                comment: lower_column_option_comment(options),
                zerofill: lower_column_option_zerofill(options),
                binary_attr: lower_column_option_binary_attr(options),
                position: lower_column_position(column_position),
            })
        }
        AlterTableOperation::AlterColumn { column_name, op } => match op {
            AlterColumnOperation::SetDefault { value } => Ok(AlterTableSpec::AlterColumnDefault {
                name: column_name.value.clone(),
                default: Some(default_value_text(&column_name.value, value, true, ctx)?),
            }),
            AlterColumnOperation::DropDefault => Ok(AlterTableSpec::AlterColumnDefault {
                name: column_name.value.clone(),
                default: None,
            }),
            other => Err(Error::unsupported(format!("ALTER COLUMN {other}"))),
        },
        AlterTableOperation::RenameColumn {
            old_column_name,
            new_column_name,
        } => {
            if old_column_name.value == RENAME_INDEX_MARKER {
                let (old_name, new_name) = split_rename_index_marker(&new_column_name.value)?;
                Ok(AlterTableSpec::RenameIndex { old_name, new_name })
            } else if let Some(name) = old_column_name.value.strip_prefix(ALTER_CHECK_MARKER) {
                Ok(AlterTableSpec::AlterCheck {
                    name: name.to_string(),
                    enforced: !new_column_name.value.eq_ignore_ascii_case("NOT ENFORCED"),
                })
            } else if let Some(name) = old_column_name.value.strip_prefix(ALTER_INDEX_MARKER) {
                Ok(AlterTableSpec::AlterIndexVisibility {
                    name: name.to_string(),
                    invisible: new_column_name.value.eq_ignore_ascii_case("INVISIBLE"),
                })
            } else {
                Ok(AlterTableSpec::RenameColumn {
                    old_name: old_column_name.value.clone(),
                    new_name: new_column_name.value.clone(),
                })
            }
        }
        AlterTableOperation::DropConstraint {
            name,
            drop_behavior,
            ..
        } => {
            if drop_behavior.is_some() {
                return Err(Error::unsupported("DROP CONSTRAINT drop behavior"));
            }
            Ok(AlterTableSpec::DropCheck {
                name: name.value.clone(),
            })
        }
        AlterTableOperation::Algorithm { algorithm, .. } => {
            Ok(AlterTableSpec::Algorithm(algorithm.to_string()))
        }
        AlterTableOperation::Lock { lock, .. } => Ok(AlterTableSpec::Lock(lock.to_string())),
        // `ALTER TABLE t AUTO_INCREMENT = n` outside the extraction fast path.
        AlterTableOperation::AutoIncrement { value, .. } => Ok(AlterTableSpec::TableOption {
            name: "AUTO_INCREMENT".to_string(),
            value: value.to_string(),
        }),
        // Marker emitted by `rewrite_alter_table_comment`.
        AlterTableOperation::SetOptionsParens { options } => {
            use sqlparser::ast::SqlOption;
            for opt in options {
                let SqlOption::KeyValue { key, value } = opt else {
                    continue;
                };
                if key
                    .value
                    .eq_ignore_ascii_case("sealdb_hypo_tiflash_replica")
                {
                    let text = match value {
                        sqlparser::ast::Expr::Value(v) => match &v.value {
                            sqlparser::ast::Value::SingleQuotedString(s)
                            | sqlparser::ast::Value::DoubleQuotedString(s) => s.clone(),
                            other => other.to_string(),
                        },
                        other => other.to_string().trim_matches(['\'', '"']).to_string(),
                    };
                    let count: u8 = text.trim().parse().map_err(|_| {
                        Error::new(
                            ERR_PARSE_ERROR,
                            format!("Invalid hypo tiflash replica '{text}'"),
                        )
                    })?;
                    return Ok(AlterTableSpec::HypoTiFlashReplica(count));
                }
                if key.value.eq_ignore_ascii_case("sealdb_table_comment") {
                    let text = match value {
                        sqlparser::ast::Expr::Value(v) => match &v.value {
                            sqlparser::ast::Value::SingleQuotedString(s)
                            | sqlparser::ast::Value::DoubleQuotedString(s) => s.clone(),
                            other => other.to_string(),
                        },
                        other => other.to_string().trim_matches(['\'', '"']).to_string(),
                    };
                    return Ok(AlterTableSpec::TableComment(text));
                }
                // Marker emitted by `rewrite_alter_table_mixed_options`: a table
                // option (COMMENT / CHARSET / COLLATE / AUTO_INCREMENT / …)
                // written inside a multi-spec ALTER TABLE.
                if let Some(name) = key
                    .value
                    .to_ascii_lowercase()
                    .strip_prefix("sealdb_alter_option_")
                {
                    let text = match value {
                        sqlparser::ast::Expr::Value(v) => match &v.value {
                            sqlparser::ast::Value::SingleQuotedString(s)
                            | sqlparser::ast::Value::DoubleQuotedString(s) => s.clone(),
                            other => other.to_string(),
                        },
                        other => other.to_string().trim_matches(['\'', '"']).to_string(),
                    };
                    return Ok(AlterTableSpec::TableOption {
                        name: name.to_ascii_uppercase(),
                        value: text,
                    });
                }
            }
            Err(Error::unsupported("ALTER TABLE SET (...)"))
        }
        AlterTableOperation::RenameTable { table_name } => {
            let name = match table_name {
                RenameTableNameKind::To(name) | RenameTableNameKind::As(name) => name,
            };
            Ok(AlterTableSpec::RenameTable {
                new_name: object_table_name(name)?,
            })
        }
        AlterTableOperation::AddConstraint { constraint, .. } => match constraint {
            TableConstraint::Index(idx) => {
                let columns = idx
                    .columns
                    .iter()
                    .map(|x| index_part(x, ctx))
                    .collect::<Result<Vec<_>>>()?;
                if columns.is_empty() {
                    return Err(Error::unsupported("INDEX without columns"));
                }
                if idx.index_type.is_some() {
                    return Err(Error::unsupported("INDEX USING type"));
                }
                let name = idx
                    .name
                    .as_ref()
                    .map(|ident| ident.value.clone())
                    .unwrap_or_else(|| default_index_name(&columns));
                let where_clause = take_partial_index_predicate(&name, ctx);
                Ok(AlterTableSpec::AddIndex(IndexDef {
                    comment: index_def_comment(&idx.index_options),
                    name,
                    columns,
                    unique: false,
                    primary: false,
                    global: index_def_global(&idx.index_options),
                    nonclustered: false,
                    clustered: false,
                    invisible: index_def_invisible(&idx.index_options),
                    where_clause,
                    fulltext: false,
                    anonymous: idx.name.is_none(),
                    hypo: false,
                }))
            }
            TableConstraint::Unique(idx) => {
                Ok(AlterTableSpec::AddIndex(lower_unique_index(idx, ctx)?))
            }
            TableConstraint::PrimaryKey(idx) => {
                Ok(AlterTableSpec::AddIndex(lower_primary_key(idx, ctx)?))
            }
            TableConstraint::ForeignKey(fk) => Ok(AlterTableSpec::AddForeignKey(
                lower_foreign_key_constraint(fk)?,
            )),
            TableConstraint::Check(check) => Ok(AlterTableSpec::AddCheck {
                name: check.name.as_ref().map(|name| name.value.clone()),
                expr: check.expr.to_string(),
                enforced: check.enforced.unwrap_or(true),
            }),
            TableConstraint::FulltextOrSpatial(idx) if idx.fulltext => {
                let columns = idx
                    .columns
                    .iter()
                    .map(|x| index_part(x, ctx))
                    .collect::<Result<Vec<_>>>()?;
                let name = idx
                    .opt_index_name
                    .as_ref()
                    .map(|ident| ident.value.clone())
                    .unwrap_or_else(|| default_index_name(&columns));
                Ok(AlterTableSpec::AddIndex(IndexDef {
                    comment: None,
                    name,
                    columns,
                    unique: false,
                    primary: false,
                    global: false,
                    nonclustered: false,
                    clustered: false,
                    invisible: false,
                    where_clause: None,
                    fulltext: true,
                    anonymous: idx.opt_index_name.is_none(),
                    hypo: false,
                }))
            }
            other => Err(Error::unsupported(format!("ALTER TABLE ADD {other}"))),
        },
        other => Err(Error::unsupported(format!("ALTER TABLE {other}"))),
    }
}

fn lower_table_indices(
    constraints: &[TableConstraint],
    ctx: &ParseContext,
) -> Result<Vec<IndexDef>> {
    let mut indices = Vec::new();
    // Whether each index name was auto-generated (empty in the statement):
    // TiDB only renames generated names, an explicit duplicate is 1061.
    let mut auto_names = Vec::new();
    for constraint in constraints {
        match constraint {
            TableConstraint::Index(idx) => {
                let columns = idx
                    .columns
                    .iter()
                    .map(|x| index_part(x, ctx))
                    .collect::<Result<Vec<_>>>()?;
                if columns.is_empty() {
                    return Err(Error::unsupported("INDEX without columns"));
                }
                // completeness wave: prefix length, functional, USING HASH.
                if idx.index_type.is_some() {
                    return Err(Error::unsupported("INDEX USING type"));
                }
                let name = idx
                    .name
                    .as_ref()
                    .map(|ident| ident.value.clone())
                    // MySQL/TiDB: `KEY (b)` → index name `b`; an expression
                    // key defaults to `expression_index`.
                    .unwrap_or_else(|| default_index_name(&columns));
                auto_names.push(idx.name.is_none());
                let where_clause = take_partial_index_predicate(&name, ctx);
                indices.push(IndexDef {
                    comment: index_def_comment(&idx.index_options),
                    name,
                    columns,
                    unique: false,
                    primary: false,
                    global: index_def_global(&idx.index_options),
                    nonclustered: false,
                    clustered: false,
                    invisible: index_def_invisible(&idx.index_options),
                    where_clause,
                    fulltext: false,
                    anonymous: idx.name.is_none(),
                    hypo: false,
                });
            }
            TableConstraint::Unique(idx) => {
                auto_names.push(idx.index_name.is_none() && idx.name.is_none());
                indices.push(lower_unique_index(idx, ctx)?);
            }
            TableConstraint::PrimaryKey(idx) => {
                auto_names.push(idx.index_name.is_none() && idx.name.is_none());
                indices.push(lower_primary_key(idx, ctx)?);
            }
            // Accept FK syntax as no-op for now (TiDB stores; enforcement is separate).
            TableConstraint::ForeignKey(_) => {}
            TableConstraint::Check(_) => return Err(Error::unsupported("CHECK constraint")),
            TableConstraint::FulltextOrSpatial(idx) => {
                if !idx.fulltext {
                    return Err(Error::unsupported("SPATIAL INDEX"));
                }
                // TiDB's InnoDB ignores a FULLTEXT key (warning 1214): keep
                // the definition so DDL can report the warning and drop it.
                let columns = idx
                    .columns
                    .iter()
                    .map(|x| index_part(x, ctx))
                    .collect::<Result<Vec<_>>>()?;
                let name = idx
                    .opt_index_name
                    .as_ref()
                    .map(|ident| ident.value.clone())
                    .unwrap_or_else(|| default_index_name(&columns));
                auto_names.push(idx.opt_index_name.is_none());
                indices.push(IndexDef {
                    comment: None,
                    name,
                    columns,
                    unique: false,
                    primary: false,
                    global: false,
                    nonclustered: false,
                    clustered: false,
                    invisible: false,
                    where_clause: None,
                    fulltext: true,
                    anonymous: idx.opt_index_name.is_none(),
                    hypo: false,
                });
            }
            other => {
                return Err(Error::unsupported(format!(
                    "CREATE TABLE constraint {other}"
                )));
            }
        }
    }
    Ok(rename_duplicate_index_names(indices, &auto_names))
}

/// TiDB `setEmptyConstraintName`: an unnamed constraint takes its first
/// column's name, and a name already taken (by a column-derived constraint
/// name, including the primary key's) gets a `_2`, `_3`, … suffix. The primary
/// key itself is stored as `PRIMARY`, but its derived name still occupies the
/// column name, so `primary key (k), key (k)` names the second index `k_2`.
/// Explicit duplicate names are left alone so DDL reports 1061 / 1068.
fn rename_duplicate_index_names(mut indices: Vec<IndexDef>, auto: &[bool]) -> Vec<IndexDef> {
    let mut used: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (pos, idx) in indices.iter().enumerate() {
        if !auto.get(pos).copied().unwrap_or(false) {
            used.insert(idx.name.to_ascii_lowercase());
        }
    }
    for (pos, idx) in indices.iter_mut().enumerate() {
        if !auto.get(pos).copied().unwrap_or(false) {
            continue;
        }
        if idx.primary {
            // The index is `PRIMARY`, but the auto name based on its first
            // column is what later unnamed constraints have to avoid.
            used.insert(default_index_name(&idx.columns).to_ascii_lowercase());
            continue;
        }
        let base = idx.name.clone();
        if used.insert(base.to_ascii_lowercase()) {
            continue;
        }
        for i in 2.. {
            let candidate = format!("{base}_{i}");
            if used.insert(candidate.to_ascii_lowercase()) {
                idx.name = candidate;
                break;
            }
        }
    }
    indices
}

fn lower_unique_index(
    idx: &sqlparser::ast::UniqueConstraint,
    ctx: &ParseContext,
) -> Result<IndexDef> {
    if idx.index_type.is_some() || !idx.include.is_empty() {
        return Err(Error::unsupported("UNIQUE INDEX option"));
    }
    let columns = idx
        .columns
        .iter()
        .map(|x| index_part(x, ctx))
        .collect::<Result<Vec<_>>>()?;
    if columns.is_empty() {
        return Err(Error::unsupported("UNIQUE INDEX without columns"));
    }
    let name = idx
        .index_name
        .as_ref()
        .or(idx.name.as_ref())
        .map(|ident| ident.value.clone())
        .unwrap_or_else(|| default_index_name(&columns));
    let where_clause = take_partial_index_predicate(&name, ctx);
    Ok(IndexDef {
        comment: index_def_comment(&idx.index_options),
        name,
        columns,
        unique: true,
        primary: false,
        global: index_def_global(&idx.index_options),
        nonclustered: false,
        clustered: false,
        invisible: index_def_invisible(&idx.index_options),
        where_clause,
        fulltext: false,
        anonymous: idx.index_name.is_none() && idx.name.is_none(),
        hypo: false,
    })
}

fn lower_primary_key(
    idx: &sqlparser::ast::PrimaryKeyConstraint,
    ctx: &ParseContext,
) -> Result<IndexDef> {
    if idx.index_type.is_some() || !idx.include.is_empty() {
        return Err(Error::unsupported("PRIMARY KEY option"));
    }
    let mut columns = idx
        .columns
        .iter()
        .map(|x| index_part(x, ctx))
        .collect::<Result<Vec<_>>>()?;
    if columns.is_empty() {
        return Err(Error::unsupported("PRIMARY KEY without columns"));
    }
    // TiDB `buildTableInfoWithCheck`: ErrPrimaryKeyOnExprColumn.
    for part in &columns {
        if let Some(text) = part.as_expression() {
            // Malformed nested array casts are rejected while the expression
            // itself is built, before the primary-key expression check.
            if let Ok(ExprNode::Cast(outer)) = parse_expr(text)
                && array_cast_target(&outer.target)
                && let ExprNode::Cast(inner) = outer.expr.as_ref()
                && array_cast_target(&inner.target)
            {
                return Err(Error::new(
                    ERR_UNSUPPORTED,
                    ARRAY_CAST_OUTSIDE_INDEX_MESSAGE,
                ));
            }
            return Err(Error::new(
                ERR_PRIMARY_KEY_ON_EXPR_COLUMN,
                "The primary key cannot be an expression index",
            ));
        }
    }
    let strip_marker = |part: &IndexPart, marker: &str| -> Option<IndexPart> {
        // The cluster marker is spliced in front of the first key part, so a
        // prefix key (`PRIMARY KEY (c(5)) CLUSTERED`) arrives here as the
        // prefix part `__sealdb_clustered__c(5)`; keep the prefix length.
        match part {
            IndexPart::Column(name) => name.strip_prefix(marker).map(IndexPart::column),
            IndexPart::Prefix { name, length } => name
                .strip_prefix(marker)
                .map(|rest| IndexPart::prefix(rest, *length)),
            IndexPart::Expression(_) => None,
        }
    };
    let nonclustered = match strip_marker(&columns[0], NONCLUSTERED_MARKER) {
        Some(rest) => {
            columns[0] = rest;
            true
        }
        None => false,
    };
    let clustered = match strip_marker(&columns[0], CLUSTERED_MARKER) {
        Some(rest) => {
            columns[0] = rest;
            true
        }
        None => false,
    };
    Ok(IndexDef {
        comment: None,
        name: "PRIMARY".to_string(),
        columns,
        unique: true,
        primary: true,
        global: index_def_global(&idx.index_options),
        nonclustered,
        clustered,
        invisible: index_def_invisible(&idx.index_options),
        where_clause: take_partial_index_predicate("PRIMARY", ctx),
        fulltext: false,
        anonymous: false,
        hypo: false,
    })
}

/// TiDB `buildIndexInfo`: an unnamed index takes its first column's name, and
/// an expression-only index is named `expression_index`.
fn default_index_name(columns: &[IndexPart]) -> String {
    match &columns[0] {
        IndexPart::Column(name) | IndexPart::Prefix { name, .. } => name.clone(),
        IndexPart::Expression(_) => "expression_index".to_string(),
    }
}

/// One index key part: a column, a prefix-index column, or an expression.
///
/// MySQL requires the extra paren pair for an expression index
/// (`KEY idx ((a + 1))`), which sqlparser keeps as `Expr::Nested`; a bare
/// `col(N)` stays a prefix index.
fn index_part(col: &sqlparser::ast::IndexColumn, ctx: &ParseContext) -> Result<IndexPart> {
    let expr = match &col.column.expr {
        // `((a + b + 1))` / `((tidb_shard(a)), a)`.
        Expr::Nested(inner) => inner.as_ref(),
        other => other,
    };
    match expr {
        Expr::Identifier(ident) => Ok(IndexPart::Column(ident.value.clone())),
        // MySQL prefix index `col(N)` parses as a function call; keep the
        // length so DDL can record it on `model.IndexColumn.Length`.
        Expr::Function(f) => {
            let prefix_length = match &f.args {
                sqlparser::ast::FunctionArguments::List(list) if list.args.len() == 1 => {
                    match list.args.first() {
                        Some(sqlparser::ast::FunctionArg::Unnamed(
                            sqlparser::ast::FunctionArgExpr::Expr(Expr::Value(
                                sqlparser::ast::ValueWithSpan {
                                    value: Value::Number(n, _),
                                    ..
                                },
                            )),
                        )) => n.parse::<i32>().ok(),
                        _ => None,
                    }
                }
                _ => None,
            };
            let Some(length) = prefix_length else {
                return Ok(IndexPart::expression(index_expr_text(expr, ctx)?));
            };
            let raw = f.name.0.last().map(|p| p.to_string()).unwrap_or_default();
            // ObjectName Display may keep MySQL backticks (`col`).
            let name = raw.trim_matches('`').trim_matches('"').to_string();
            if name.is_empty() {
                return Err(Error::unsupported(format!("INDEX column {f}")));
            }
            Ok(IndexPart::prefix(name, length))
        }
        other => Ok(IndexPart::expression(index_expr_text(other, ctx)?)),
    }
}

/// `field.Text()` spelling of an index expression, used by SHOW CREATE TABLE
/// and `information_schema.tidb_indexes`.
fn index_expr_text(expr: &Expr, ctx: &ParseContext) -> Result<String> {
    // Functional-index key parts are allowed to contain `CAST(.. AS .. ARRAY)`;
    // the DDL layer validates its placement and element type afterwards.
    let previous = ctx.allow_array_cast.replace(true);
    let lowered = lower_expr(expr, ctx);
    ctx.allow_array_cast.set(previous);
    let text = lowered?.restore_string();
    // TiDB stores `GeneratedExprString` with the charset introducer each
    // literal was written with (`_utf8'$.p'`); the lowered AST drops it, so
    // replay the source text's introducers onto the rendered literals.
    Ok(apply_charset_introducers(&text, &format!("{expr}")))
}

/// Charset introducer names an index-part expression wrote, in source order.
fn source_charset_introducers(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            i = skip_quoted(bytes, i);
            continue;
        }
        if bytes[i] == b'_' && (i == 0 || !ident(bytes[i - 1])) {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && ident(bytes[j]) {
                j += 1;
            }
            let mut k = j;
            while k < bytes.len() && bytes[k] == b' ' {
                k += 1;
            }
            if j > start && k < bytes.len() && (bytes[k] == b'\'' || bytes[k] == b'"') {
                out.push(source[start..j].to_ascii_lowercase());
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Prefix the k-th single-quoted literal of `rendered` with the k-th introducer
/// of `source` (`cast(json_extract(j, '$.p') as …)` → `… _utf8'$.p' …`).
fn apply_charset_introducers(rendered: &str, source: &str) -> String {
    let introducers = source_charset_introducers(source);
    if introducers.is_empty() {
        return rendered.to_string();
    }
    let bytes = rendered.as_bytes();
    let mut spans: Vec<usize> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\'' {
            i += 1;
            continue;
        }
        spans.push(i);
        let mut j = i + 1;
        loop {
            if j >= bytes.len() {
                break;
            }
            if bytes[j] == b'\\' {
                j += 2;
                continue;
            }
            if bytes[j] == b'\'' {
                if j + 1 < bytes.len() && bytes[j + 1] == b'\'' {
                    j += 2;
                    continue;
                }
                j += 1;
                break;
            }
            j += 1;
        }
        i = j;
    }
    if spans.len() != introducers.len() {
        return rendered.to_string();
    }
    let mut out = String::with_capacity(rendered.len() + spans.len() * 6);
    let mut last = 0;
    for (start, introducer) in spans.iter().zip(&introducers) {
        out.push_str(&rendered[last..*start]);
        out.push('_');
        out.push_str(introducer);
        last = *start;
    }
    out.push_str(&rendered[last..]);
    out
}

/// Replay source charset introducers on a generated-column expression, whose
/// restore already prefixes string literals with `_utf8mb4`.
fn replay_generated_charset_introducers(rendered: &str, source: &str) -> String {
    let introducers = source_charset_introducers(source);
    if introducers.is_empty() {
        return rendered.to_string();
    }
    let mut out = String::with_capacity(rendered.len());
    let bytes = rendered.as_bytes();
    let mut idx = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'_' && rendered[i..].starts_with("_utf8mb4'") {
            if idx < introducers.len() {
                out.push('_');
                out.push_str(&introducers[idx]);
                idx += 1;
            } else {
                out.push_str("_utf8mb4");
            }
            i += "_utf8mb4".len();
            continue;
        }
        if bytes[i] == b'\'' {
            if idx < introducers.len() {
                out.push('_');
                out.push_str(&introducers[idx]);
                idx += 1;
            }
            out.push('\'');
            i += 1;
            while i < bytes.len() {
                let b = bytes[i];
                out.push(b as char);
                i += 1;
                if b == b'\\' && i < bytes.len() {
                    out.push(bytes[i] as char);
                    i += 1;
                } else if b == b'\'' {
                    if i < bytes.len() && bytes[i] == b'\'' {
                        out.push('\'');
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            continue;
        }
        let ch = rendered[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// `CHAR(32)` length text; `VARCHAR(MAX)` has no MySQL length and keeps `MAX`.
fn character_length(len: &sqlparser::ast::CharacterLength) -> String {
    match len {
        sqlparser::ast::CharacterLength::IntegerLength { length, .. } => length.to_string(),
        sqlparser::ast::CharacterLength::Max => "MAX".to_string(),
    }
}

/// `CAST(x AS TIME(31))` / `DATETIME(31)` / `TIMESTAMP(31)`: MySQL rejects a
/// fractional precision above 6 at prepare time (`ER_TOO_BIG_PRECISION`), even
/// when the cast is never evaluated (no matching rows).
fn check_cast_temporal_precision(tp: &DataType) -> Result<()> {
    let fsp = match tp {
        DataType::Time(fsp, _) | DataType::Timestamp(fsp, _) => *fsp,
        DataType::Datetime(fsp) => *fsp,
        _ => None,
    };
    if let Some(fsp) = fsp
        && fsp > 6
    {
        return Err(Error::new(
            ERR_TOO_BIG_PRECISION,
            format!("Too-big precision {fsp} specified for 'CAST'. Maximum is 6."),
        ));
    }
    Ok(())
}

fn data_type_name(tp: &DataType) -> String {
    match tp {
        DataType::Int(_) | DataType::Integer(_) | DataType::BigInt(_) | DataType::TinyInt(_) => {
            "SIGNED".to_string()
        }
        DataType::IntUnsigned(_)
        | DataType::IntegerUnsigned(_)
        | DataType::BigIntUnsigned(_)
        | DataType::TinyIntUnsigned(_)
        | DataType::Unsigned
        | DataType::UnsignedInteger => "UNSIGNED".to_string(),
        // MySQL `FLOAT` is float32; `DOUBLE`/`REAL` stay float64.
        DataType::Float(_) => "FLOAT".to_string(),
        DataType::Double(_) | DataType::Real => "DOUBLE".to_string(),
        DataType::Decimal(info) | DataType::Numeric(info) => match info {
            sqlparser::ast::ExactNumberInfo::PrecisionAndScale(p, s) => {
                format!("DECIMAL({p},{s})")
            }
            sqlparser::ast::ExactNumberInfo::Precision(p) => format!("DECIMAL({p})"),
            sqlparser::ast::ExactNumberInfo::None => "DECIMAL".to_string(),
        },
        // `CAST(x AS CHAR(32))` keeps its length: a view column created from
        // it is `varchar(32)`, not a bare `varchar` (TiDB `Flen`/`Decimal`).
        DataType::Char(len) => match len {
            Some(len) => format!("CHAR({})", character_length(len)),
            None => "CHAR".to_string(),
        },
        DataType::Varchar(len) => match len {
            Some(len) => format!("VARCHAR({})", character_length(len)),
            None => "VARCHAR".to_string(),
        },
        DataType::Text | DataType::String(_) => "CHAR".to_string(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod unicode_literal_tests {
    use super::*;
    use crate::ast::expressions::ExprNode;
    use sealdb_types::Datum;

    #[test]
    fn preserves_utf8_string_literal() {
        let stmts = parse_sql("SELECT 'ä', 'ß'").unwrap();
        match &stmts[0] {
            Statement::Select(sel) => {
                let d0 = match &sel.fields[0].expr {
                    ExprNode::Value(v) => &v.datum,
                    other => panic!("expected value, got {other:?}"),
                };
                let d1 = match &sel.fields[1].expr {
                    ExprNode::Value(v) => &v.datum,
                    other => panic!("expected value, got {other:?}"),
                };
                assert_eq!(d0, &Datum::Bytes("ä".as_bytes().to_vec()));
                assert_eq!(d1, &Datum::Bytes("ß".as_bytes().to_vec()));
            }
            other => panic!("expected select, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod hex_literal_tests {
    use super::*;
    use crate::ast::expressions::ExprNode;

    #[test]
    fn lower_0x80() {
        let expr = crate::sqlparser_bridge::parse_expr("0x80").unwrap();
        match expr {
            // Binary literal datum: `0x80` keeps one raw byte instead of a
            // number, so string contexts compare and print the bytes.
            ExprNode::Value(v) => assert_eq!(v.datum, Datum::Bit(vec![0x80])),
            other => panic!("unexpected {other:?}"),
        }
    }
}

#[cfg(test)]
mod bang_not2_tests {
    use super::*;
    use crate::ast::expressions::ExprNode;
    use crate::opcode::Op;

    #[test]
    fn rewrite_bang_paren_to_not2() {
        let stmts = parse_sql("select !(1 + 2)").unwrap();
        match &stmts[0] {
            Statement::Select(sel) => match &sel.fields[0].expr {
                ExprNode::Unary(u) => {
                    assert_eq!(u.op, Op::Not2);
                    assert_eq!(sel.fields[0].expr.restore_string(), "!(1 + 2)");
                }
                other => panic!("expected Not2 unary, got {other:?}"),
            },
            other => panic!("expected select, got {other:?}"),
        }
    }

    #[test]
    fn leaves_not_equal_alone() {
        let stmts = parse_sql("select 1 != 2").unwrap();
        match &stmts[0] {
            Statement::Select(sel) => match &sel.fields[0].expr {
                ExprNode::Binary(b) => assert_eq!(b.op, Op::Ne),
                other => panic!("expected !=, got {other:?}"),
            },
            other => panic!("expected select, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod hint_warning_tests {
    use super::*;

    fn codes(sql: &str) -> Vec<i32> {
        hint_warnings(sql)
            .into_iter()
            .map(|(code, _)| code)
            .collect()
    }

    #[test]
    fn flags_hint_in_wrong_position() {
        assert_eq!(
            codes("select count(*) /*+ stream_agg() */ from t where a > 1"),
            vec![8066]
        );
        assert_eq!(codes("select 1 from /*+ test1() */ t"), vec![8066]);
    }

    #[test]
    fn flags_unknown_hint_name() {
        let warnings = hint_warnings("select /*+ unknown_hint(c1)*/ 1");
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].0, 8061);
        assert_eq!(
            warnings[0].1,
            "Optimizer hint unknown_hint is not supported by TiDB and is ignored"
        );
    }

    #[test]
    fn accepts_known_hints_and_plain_sql() {
        assert!(codes("select /*+ stream_agg() */ count(*) from t").is_empty());
        assert!(codes("select /*+ use_index(t idx) */ * from t").is_empty());
        assert!(codes("select /*+ qb_name(qb t) order_index(t@qb idx) */ * from t").is_empty());
        assert!(codes("select count(*) from t").is_empty());
    }

    #[test]
    fn flags_deprecated_index_merge_join_with_tables() {
        // TiDB `hint.go` `case HintINLMJ`: table arguments → warning 1815 and
        // the hint is dropped; a bare `/*+ INL_MERGE_JOIN */` stays silent.
        let warnings = hint_warnings("select /*+ inl_merge_join(t1, t2) */ * from t1, t2");
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].0, 1815);
        assert_eq!(
            warnings[0].1,
            "The INDEX MERGE JOIN hint is deprecated for usage, try other hints."
        );
        assert_eq!(
            codes("select /*+ index_merge_join(t1@qb, t2) */ * from t1, t2"),
            vec![1815]
        );
        assert!(codes("select /*+ inl_merge_join */ * from t1, t2").is_empty());
    }
}

#[cfg(test)]
mod field_text_tests {
    use super::*;

    #[test]
    fn drops_special_comment_markers() {
        // TiDB `SpecFieldPattern` + `TrimComment`: the trailing `*/` goes away
        // but the hint body stays part of the select-list text.
        assert_eq!(
            trim_field_comment("count(*) /*+ stream_agg() */"),
            "count(*) /*+ stream_agg() "
        );
        assert_eq!(
            trim_field_comment("a+1 /*!80000 INVISIBLE */"),
            "a+1  INVISIBLE "
        );
        // No comment: the text is returned verbatim.
        assert_eq!(trim_field_comment("a + b"), "a + b");
        assert_eq!(trim_field_comment("count(*)"), "count(*)");
    }
}

#[cfg(test)]
mod paren_from_tests {
    use super::*;

    #[test]
    fn unwraps_paren_table_and_comma_list() {
        parse_sql("select * from (t)").expect("FROM (t)");
        parse_sql("select * from (t as a, t2 as b)").expect("FROM (t, t2)");
        parse_sql("select * from (t as a cross join t2 as b)").expect("FROM (t JOIN t2)");
        // A single parenthesized table as a JOIN operand: `(t0) JOIN t49`.
        parse_sql("select * from (t0) join t49 where true").expect("FROM (t0) JOIN t49");
        parse_sql("select * from (t0) left outer join t1 on ('x')")
            .expect("FROM (t0) LEFT JOIN t1");
    }

    #[test]
    fn unwraps_union_derived_arm_parens() {
        let sql = "select * from ((select 4 as a) union all (select 33 as a)) tmp order by a desc limit 1";
        let rewritten = rewrite_mysql_union_derived_parens(sql);
        assert!(
            rewritten.contains("select 4 as a union all select 33 as a"),
            "rewrite failed: {rewritten}"
        );
        parse_sql(&rewritten).expect("rewritten union derived");
        parse_sql(sql).expect("union derived with arm parens");
        parse_sql("select * from ((select 4 as a) union all (select 33 as a)) as tmp")
            .expect("union derived with AS");
    }

    #[test]
    fn cast_charset_round_trips() {
        for sql in [
            "cast(a as char character set latin1)",
            "cast(a as char charset latin1)",
        ] {
            let expr = parse_expr(sql).expect("cast charset parses");
            assert_eq!(
                expr.restore_string_generated(),
                "cast(`a` as char charset latin1)"
            );
        }
    }

    #[test]
    fn keeps_derived_subquery_parens() {
        let err = parse_sql("select * from (select 1) x");
        // Must not strip subquery parens into invalid SQL; either OK or a
        // derived-table error — never a raw sqlparser "joined table" miss.
        if let Err(e) = err {
            let msg = e.to_string();
            assert!(
                !msg.contains("joined table"),
                "subquery parens were stripped: {msg}"
            );
        }
    }
}

#[cfg(test)]
mod grantee_tests {
    use super::*;

    fn grant_users(sql: &str) -> Vec<UserIdentity> {
        match &parse_sql(sql).unwrap()[0] {
            Statement::Grant(stmt) => stmt.users.clone(),
            other => panic!("expected GRANT, got {other:?}"),
        }
    }

    #[test]
    fn unquoted_user_host_splits_account() {
        // MySQL tokenizes `myuser@localhost` as one identifier, but it still
        // means account `myuser` on host `localhost`.
        assert_eq!(
            grant_users("GRANT SELECT ON d.* TO myuser@localhost"),
            vec![UserIdentity::new("myuser", "localhost")]
        );
    }

    #[test]
    fn quoted_user_host_matches_unquoted() {
        assert_eq!(
            grant_users("GRANT SELECT ON d.* TO 'myuser'@'localhost'"),
            vec![UserIdentity::new("myuser", "localhost")]
        );
    }

    #[test]
    fn quoted_whole_name_stays_username() {
        // `'myuser@localhost'` is a single user name on the default host.
        assert_eq!(
            grant_users("GRANT SELECT ON d.* TO 'myuser@localhost'"),
            vec![UserIdentity::new("myuser@localhost", "%")]
        );
    }

    #[test]
    fn bare_user_defaults_to_percent_host() {
        assert_eq!(
            grant_users("GRANT SELECT ON d.* TO datuser"),
            vec![UserIdentity::new("datuser", "%")]
        );
    }
}

#[cfg(test)]
mod clustered_suffix_tests {
    use super::*;

    fn err_code_and_msg(sql: &str) -> (i32, String) {
        match parse_sql(sql) {
            Ok(stmts) => panic!("expected error for {sql}, got {} stmts", stmts.len()),
            Err(e) => (e.code, e.message),
        }
    }

    #[test]
    fn inline_unique_key_clustered_is_syntax_error() {
        let (code, msg) = err_code_and_msg("create table t (a varchar(255) unique key clustered)");
        assert_eq!(code, ERR_PARSE_ERROR);
        assert!(
            msg.contains("line 1 column 51 near \"clustered)\" "),
            "{msg}"
        );
    }

    #[test]
    fn column_clustered_is_syntax_error() {
        let (code, _) = err_code_and_msg("create table t (a varchar(255) clustered)");
        assert_eq!(code, ERR_PARSE_ERROR);
    }

    #[test]
    fn secondary_index_clustered_is_8200() {
        let (code, msg) = err_code_and_msg("create table t (a varchar(255), key(a) clustered)");
        assert_eq!(code, ERR_UNSUPPORTED_DDL_OPERATION);
        assert!(
            msg.contains("CLUSTERED/NONCLUSTERED keyword is only supported for primary key"),
            "{msg}"
        );
    }

    #[test]
    fn temp_index_hint_for() {
        assert_eq!(
            rewrite_index_hint_for("select * from t use index for join(idx)"),
            "select * from t use index (idx)"
        );
        parse_sql("select * from t use index for join(idx)").unwrap();
    }

    #[test]
    fn primary_key_clustered_is_accepted() {
        parse_sql("create table t (a int, primary key(a) clustered)").unwrap();
        parse_sql("create table t (a int primary key nonclustered)").unwrap();
    }

    #[test]
    fn into_outfile_is_structured_not_marker_alias() {
        for sql in [
            "SELECT 1 INTO OUTFILE '/tmp/out'",
            "SELECT 1 INTO DUMPFILE \"/tmp/out\"",
        ] {
            let stmts = parse_sql(sql).unwrap();
            assert_eq!(stmts.len(), 1, "{sql}");
            let Statement::Select(select) = &stmts[0] else {
                panic!("expected Select for {sql}, got {:?}", stmts[0]);
            };
            assert!(select.into_outfile, "{sql}");
            assert!(!select.text.contains("__sealdb"), "{sql}: {}", select.text);
            let mut ctx = crate::format::RestoreCtx::new();
            stmts[0].restore(&mut ctx).unwrap();
            assert!(!ctx.into_string().contains("__sealdb"), "{sql}");
        }

        // A set operation records the flag on its first arm.
        let stmts = parse_sql("SELECT 1 UNION ALL SELECT 2 INTO OUTFILE '/tmp/out'").unwrap();
        let Statement::SetOpr(set) = &stmts[0] else {
            panic!("expected SetOpr, got {:?}", stmts[0]);
        };
        assert!(set.first.into_outfile);

        // Quoted occurrences are ordinary strings, not the outfile clause.
        for sql in ["SELECT '__sealdb_into_outfile'", "SELECT 'INTO OUTFILE'"] {
            let stmts = parse_sql(sql).unwrap();
            let Statement::Select(select) = &stmts[0] else {
                panic!("expected Select for {sql}, got {:?}", stmts[0]);
            };
            assert!(!select.into_outfile, "{sql}");
        }
    }

    #[test]
    fn set_character_set_lowers_to_dedicated_statement() {
        for (sql, expected) in [
            ("SET CHARACTER SET latin1", "latin1"),
            ("SET CHARACTER SET 'utf8mb4'", "utf8mb4"),
            ("SET /* c */ CHARACTER /* c */ SET DEFAULT", "DEFAULT"),
            ("# lead\nSET CHARACTER SET default", "default"),
        ] {
            let stmts = parse_sql(sql).unwrap();
            assert_eq!(stmts.len(), 1, "{sql}");
            let Statement::SetCharacterSet(stmt) = &stmts[0] else {
                panic!("expected SetCharacterSetStmt for {sql}, got {:?}", stmts[0]);
            };
            assert_eq!(stmt.charset, expected, "{sql}");
        }
        let stmts = parse_sql("SET CHARACTER SET latin1; SET CHARACTER SET 'utf8mb4'").unwrap();
        assert_eq!(stmts.len(), 2);
        let Statement::SetCharacterSet(first) = &stmts[0] else {
            panic!("expected SetCharacterSetStmt, got {:?}", stmts[0]);
        };
        assert_eq!(first.charset, "latin1");
        let Statement::SetCharacterSet(second) = &stmts[1] else {
            panic!("expected SetCharacterSetStmt, got {:?}", stmts[1]);
        };
        assert_eq!(second.charset, "utf8mb4");
        let mut ctx = crate::format::RestoreCtx::new();
        stmts[0].restore(&mut ctx).unwrap();
        assert_eq!(ctx.into_string(), "SET CHARACTER SET 'latin1'");

        // The old private assignment name is ordinary syntax now.
        let stmts = parse_sql("SET __sealdb_character_set__ = 'utf8mb4'").unwrap();
        assert!(matches!(
            &stmts[0],
            Statement::Set(set)
                if set.assignments.len() == 1
                    && set.assignments[0].name == "__sealdb_character_set__"
        ));
    }
}

#[cfg(test)]
mod internal_function_namespace_tests {
    use super::*;
    use crate::ast::expressions::ExprNode;
    use crate::ast::internal as intr;

    fn parse_err(sql: &str) -> (i32, String) {
        match parse_sql(sql) {
            Ok(_) => panic!("expected error for `{sql}`"),
            Err(e) => (e.code, e.message),
        }
    }

    #[test]
    fn rejects_direct_calls_to_every_internal_function() {
        for name in intr::REWRITER_FUNCTIONS
            .iter()
            .chain(intr::LOWERING_FUNCTIONS)
        {
            let sql = format!("SELECT {name}(1)");
            let (code, msg) = parse_err(&sql);
            assert_eq!(code, ERR_UNKNOWN_FUNCTION, "{name}: {msg}");
            assert_eq!(
                msg,
                format!("FUNCTION {} does not exist", name.to_ascii_lowercase()),
                "{name}"
            );
        }
    }

    #[test]
    fn rejects_quoted_qualified_and_commented_calls() {
        for sql in [
            "SELECT `__sealdb_bang`(1)",
            "SELECT `__SEALDB_GETVAR`('@a')",
            "SELECT db.__like_escape('!', 'a', 'a', 0, 0)",
            "SELECT /*!50000 __collate('a', 'utf8mb4_bin') */",
            "SELECT \"__sealdb_bang\"(1)",
            "SELECT 1 WHERE __SEALDB_TRIM_BOTH /* x */ ('a', 'b') = 'a'",
        ] {
            let (code, msg) = parse_err(sql);
            assert_eq!(code, ERR_UNKNOWN_FUNCTION, "{sql}: {msg}");
            assert!(
                msg.starts_with("FUNCTION ") && msg.ends_with(" does not exist"),
                "{msg}"
            );
        }
        assert_eq!(
            parse_err("SELECT db.__like_escape('!', 'a', 'a', 0, 0)").1,
            "FUNCTION db.__like_escape does not exist"
        );
        assert_eq!(
            parse_err("SELECT `__SEALDB_GETVAR`('@a')").1,
            "FUNCTION __sealdb_getvar does not exist"
        );
    }

    #[test]
    fn allows_names_in_strings_comments_and_ordinary_identifiers() {
        parse_sql("SELECT '__sealdb_bang(1)'").unwrap();
        parse_sql("SELECT 1 /* __sealdb_bang(1) */").unwrap();
        parse_sql("SELECT 1 -- __sealdb_bang(1)\n").unwrap();
        parse_sql("SELECT 1 # __sealdb_bang(1)\n").unwrap();
        parse_sql("SELECT __user_col FROM __user_tbl").unwrap();
        parse_sql("INSERT INTO __user_tbl (a) VALUES (1)").unwrap();
    }

    #[test]
    fn rewrites_and_lowering_still_produce_internal_functions() {
        parse_sql("SELECT !(1 = 2)").unwrap();
        parse_sql("SELECT CHARSET('a')").unwrap();
        parse_sql("SELECT INTERVAL(3, 1, 2)").unwrap();
        parse_sql("SELECT TRIM(LEADING 'x' FROM 'xxa')").unwrap();
        parse_sql("SELECT 'a' LIKE 'a' ESCAPE '!'").unwrap();
        parse_sql("SELECT CHAR(77 USING utf8mb4)").unwrap();
        parse_sql("SELECT @v := 1").unwrap();
        parse_sql("SELECT _utf8mb4'a'").unwrap();
        let expr = parse_expr("TRIM(LEADING 'x' FROM a)").unwrap();
        assert!(
            matches!(expr, ExprNode::Func(f) if f.name.eq_ignore_ascii_case(intr::TRIM_LEADING))
        );
        assert_eq!(
            parse_expr("__sealdb_trim_leading('x', a)")
                .unwrap_err()
                .code,
            ERR_UNKNOWN_FUNCTION
        );
    }

    #[test]
    fn parse_expr_lowers_extract_without_ddl_fallback() {
        let expr = parse_expr("EXTRACT(YEAR FROM '1998-11-23')").unwrap();
        assert!(matches!(&expr, ExprNode::Func(f) if f.name.eq_ignore_ascii_case("extract")));
        assert_eq!(expr.restore_string(), "extract(year from '1998-11-23')");
    }

    #[test]
    fn restore_round_trips_internal_syntax_without_leaking_names() {
        for (sql, expected) in [
            (
                "SELECT TRIM(LEADING 'x' FROM a)",
                "trim(leading 'x' from `a`)",
            ),
            (
                "SELECT TRIM(TRAILING 'x' FROM a)",
                "trim(trailing 'x' from `a`)",
            ),
            ("SELECT TRIM(BOTH 'x' FROM a)", "trim(both 'x' from `a`)"),
            ("SELECT a LIKE 'x%' ESCAPE '!'", "`a` like 'x%' escape '!'"),
            (
                "SELECT a NOT LIKE 'x%' ESCAPE '!'",
                "`a` not like 'x%' escape '!'",
            ),
            (
                "SELECT a ILIKE 'x%' ESCAPE '!'",
                "`a` ilike 'x%' escape '!'",
            ),
            ("SELECT CHAR(77 USING utf8mb4)", "char(77 using utf8mb4)"),
        ] {
            let stmts = parse_sql(sql).unwrap();
            let Statement::Select(sel) = &stmts[0] else {
                panic!("select expected")
            };
            let restored = sel.fields[0].expr.restore_string();
            assert_eq!(restored, expected, "{sql}");
            assert!(!restored.contains("__"), "{sql}: {restored}");
            parse_sql(&format!("SELECT {restored}"))
                .unwrap_or_else(|e| panic!("{sql} -> {restored}: {e:?}"));
        }
    }
}
