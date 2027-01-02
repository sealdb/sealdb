use std::any::TypeId;

use sqlparser::ast::{
    BeginTransactionKind, BinaryOperator, CastKind, ColumnOption, ContextModifier, DataType,
    DateTimeField, Expr, ExtractSyntax, Function, FunctionArg, FunctionArgExpr,
    FunctionArgumentList, FunctionArguments, GroupByExpr, Ident, Interval, ObjectName, ObjectType,
    OptimizerHint, OptimizerHintStyle, SelectItem, Set, SetAssignment, SetExpr, Statement,
    TableFactor, TransactionModifier, UnaryOperator, Value,
};
use sqlparser::dialect::{Dialect, MySqlDialect, Precedence};
use sqlparser::keywords::Keyword;
use sqlparser::parser::{Parser, ParserError};
use sqlparser::tokenizer::{
    Location, Span, Token, TokenWithSpan, Tokenizer, TokenizerError, Whitespace,
};

use crate::ast::CheckDef;
use crate::ast::ExplainFormat;
use crate::ast::RequireClause;
use crate::ast::Statement as SealdbStatement;
use crate::ast::ddl::{
    AlterDatabaseStmt, AlterTableSpec, IndexUpdate, PartitionDef, PartitionOption,
    SequenceOptionSet, TableName, TtlInfo,
};
use crate::ast::dml::CteMaterialize;
use crate::ast::internal;
use crate::ast::misc::{
    AddQueryWatchStmt, AddStatsExtendedStmt, AdminReloadStatsExtendedStmt, AlterInstanceStmt,
    AlterPlacementPolicyStmt, AlterResourceGroupStmt, AlterUserStmt, BRIEStmt, BinlogStmt,
    CalibrateResourceStmt, ChangeStmt, CleanupTableLockStmt, CompactTableStmt,
    CreatePlacementPolicyStmt, CreateResourceGroupStmt, CreateUserStmt, DistributeTableStmt,
    DoStmt, DropPlacementPolicyStmt, DropQueryWatchStmt, DropResourceGroupStmt,
    DropStatsExtendedStmt, DropStatsStmt, DropUserStmt, FlashBackDatabaseStmt, FlashBackTableStmt,
    FlashBackToTimestampStmt, GrantLevel, GrantLevelType, GrantRoleStmt, GrantStmt, ImportIntoStmt,
    LoadStatsStmt, LockStatsStmt, LockTablesStmt, OptimizeTableStmt, PasswordExpireOption,
    PlanReplayerStmt, PrivElem, PrivilegeType, RecommendIndexStmt, RecoverTableStmt,
    RenameUserStmt, RepairTableStmt, RevokeRoleStmt, RevokeStmt, SetCharacterSetStmt,
    SetDefaultRoleStmt, SetPwdStmt, SetResourceGroupStmt, SetRoleKind, ShowStmt, ShowStmtKind,
    ShowVarScope, ShutdownStmt, SplitRegionStmt, TableLockItem, TableLockType, TraceStmt,
    UnlockStatsStmt, UserIdentity, UserSpec, UserToUser,
};
use sealdb_errno::{
    ERR_PARSE_ERROR, ERR_TTL_NO_CONFIG, ERR_TTL_TEMPORARY_TABLE, ERR_UNSUPPORTED_DDL_OPERATION,
    Error,
};

/// TiDB-facing dialect. sqlparser's MySQL dialect is the starting point;
/// extra TiDB syntax is handled by dialect hooks + lowering.
///
/// Grammar extensions:
/// - table versioning, used only to carry TiDB `FROM t AS OF TIMESTAMP <expr>`
///   through sqlparser as its native `TIMESTAMP AS OF <expr>` `TableVersion`
///   AST node (`Lowering` rejects a user-written version clause unless the
///   rewrite recorded one);
/// - TiDB column attributes `ZEROFILL`, `BINARY`, and
///   `AUTO_RANDOM[(shard[, range])]`, carried as structured
///   `ColumnOption::DialectSpecific` tokens instead of comment markers;
/// - MySQL/TiDB `expr MOD expr` as the `%` `BinaryOperator::Modulo` infix
///   operator (`MOD(a, b)` stays an ordinary function call);
/// - MySQL/TiDB unary `! expr` as `UnaryOperator::BangNot` with TiDB's unary
///   precedence (same as unary `-`);
/// - MySQL `CHARSET(expr)` and `INTERVAL(N, …)` calls (both reserved words in
///   sqlparser) and `CHAR(expr … USING charset)` parsed directly into function
///   calls instead of pre-parse text renames;
/// - MySQL composite interval units (`INTERVAL '2:30' MINUTE_SECOND`,
///   `EXTRACT(DAY_SECOND FROM …)`) as `DateTimeField::Custom`;
/// - MySQL `CAST(expr AS CHAR[(_)] [CHARSET|CHARACTER SET] cs [ARRAY])` as an
///   `Expr::Cast` whose `DataType::Custom` carries the target charset;
/// - MySQL `TRIM([BOTH|LEADING|TRAILING] FROM <expr>)` with the default
///   single-space trim pattern filled in as `Expr::Trim`;
/// - MySQL binary literals (`0b101`) parsed as the equivalent byte-aligned
///   `Value::HexStringLiteral` instead of being treated as identifiers;
/// - TiDB `BEGIN PESSIMISTIC|OPTIMISTIC` and
///   `START TRANSACTION PESSIMISTIC|OPTIMISTIC` transaction modes parsed
///   structurally;
/// - MySQL `SET @v := expr` assignments parsed with the `:=` operator instead
///   of text replacing it with `=`;
/// - MySQL column option `CHARSET <name>` parsed as
///   `ColumnOption::CharacterSet` (the spelling sqlparser only accepts as
///   `CHARACTER SET`);
/// - TiDB `NEXT VALUE FOR <sequence>` parsed as the equivalent `nextval`
///   function call;
/// - MySQL/TiDB plural `DROP TABLES …` parsed as `Statement::Drop` of tables;
/// - MySQL `UPDATE IGNORE` / `DELETE IGNORE` parsed structurally with a
///   marker optimizer hint carrying the ignore flag to lowering;
/// - MySQL type aliases (`int1`…`int4`, `SERIAL`, `NATIONAL CHAR*`,
///   `UNSIGNED|SIGNED INT` and `REAL(M,D)`), `DELETE t.* FROM`, `LOCK IN
///   SHARE MODE`, `GROUP BY … ASC|DESC`, `TABLESAMPLE …` and `\N` normalized
///   at the token level after tokenization, before parsing; `ALTER … DROP KEY`
///   → `DROP INDEX`, `SHOW ENGINES|MASTER STATUS|PRIVILEGES|WARNINGS|…`
///   catalog statements and `FOR UPDATE|SHARE OF t1, t2` target lists
///   normalized the same way.

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TiDBDialect {
    mysql: MySqlDialect,
}

impl TiDBDialect {
    pub fn new() -> Self {
        Self {
            mysql: MySqlDialect {},
        }
    }
}

pub fn dialect() -> TiDBDialect {
    TiDBDialect::new()
}

fn peek_unquoted_word_is(parser: &Parser, expected: &str) -> bool {
    peek_nth_unquoted_word_is(parser, 0, expected)
}

fn peek_nth_unquoted_word_is(parser: &Parser, index: usize, expected: &str) -> bool {
    matches!(
        &parser.peek_nth_token_ref(index).token,
        Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(expected)
    )
}

/// TiDB `BEGIN PESSIMISTIC|OPTIMISTIC` and
/// `START TRANSACTION PESSIMISTIC|OPTIMISTIC`. The pessimistic flag is carried
/// to lowering as `modifier = Immediate` plus `has_end_keyword = true` (the
/// latter is never set by sqlparser's simple `BEGIN`, so user-written
/// `BEGIN IMMEDIATE` cannot collide).
fn parse_tidb_transaction(parser: &mut Parser) -> Option<Result<Statement, ParserError>> {
    let (begin, prefix_len) = if peek_unquoted_word_is(parser, "BEGIN") {
        (true, 1)
    } else if peek_unquoted_word_is(parser, "START")
        && peek_nth_unquoted_word_is(parser, 1, "TRANSACTION")
    {
        (false, 2)
    } else {
        return None;
    };
    let pessimistic = peek_nth_unquoted_word_is(parser, prefix_len, "PESSIMISTIC");
    let optimistic = peek_nth_unquoted_word_is(parser, prefix_len, "OPTIMISTIC");
    if !pessimistic && !optimistic {
        return None;
    }
    for _ in 0..=prefix_len {
        parser.next_token();
    }
    let transaction = if begin {
        match parser.parse_one_of_keywords(&[Keyword::TRANSACTION, Keyword::WORK, Keyword::TRAN]) {
            Some(Keyword::TRANSACTION) => Some(BeginTransactionKind::Transaction),
            Some(Keyword::WORK) => Some(BeginTransactionKind::Work),
            Some(Keyword::TRAN) => Some(BeginTransactionKind::Tran),
            _ => None,
        }
    } else {
        Some(BeginTransactionKind::Transaction)
    };
    let modes = match parser.parse_transaction_modes() {
        Ok(modes) => modes,
        Err(err) => return Some(Err(err)),
    };
    Some(Ok(Statement::StartTransaction {
        modes,
        begin,
        transaction,
        modifier: pessimistic.then_some(TransactionModifier::Immediate),
        statements: Vec::new(),
        exception: None,
        has_end_keyword: pessimistic,
    }))
}

fn token_is_plain_space(token: &Token) -> bool {
    matches!(
        token,
        Token::Whitespace(Whitespace::Space | Whitespace::Newline | Whitespace::Tab)
    )
}

fn next_token_after_plain_space(tokens: &[TokenWithSpan], mut index: usize) -> usize {
    while tokens
        .get(index)
        .is_some_and(|token| token_is_plain_space(&token.token))
    {
        index += 1;
    }
    index
}

fn token_is_unquoted_word(token: &Token, expected: &str) -> bool {
    matches!(
        token,
        Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(expected)
    )
}

fn replacement_word(word: &str, source: &TokenWithSpan) -> TokenWithSpan {
    TokenWithSpan {
        token: Token::make_word(word, None),
        span: source.span,
    }
}

/// MySQL type aliases normalized on the token stream (quoted identifiers,
/// strings and comments are already tokenized, so they cannot be touched).
fn normalize_type_alias_tokens(tokens: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    // TiDB `int1`…`int4` and MySQL `SERIAL` column type aliases.
    let mut out = Vec::with_capacity(tokens.len());
    for token in tokens {
        if let Token::Word(word) = &token.token
            && word.quote_style.is_none()
        {
            let canonical: Option<&[&str]> = if word.value.eq_ignore_ascii_case("int1") {
                Some(&["tinyint"])
            } else if word.value.eq_ignore_ascii_case("int2") {
                Some(&["smallint"])
            } else if word.value.eq_ignore_ascii_case("int3") {
                Some(&["mediumint"])
            } else if word.value.eq_ignore_ascii_case("int4") {
                Some(&["int"])
            } else if word.value.eq_ignore_ascii_case("serial") {
                Some(&[
                    "bigint",
                    "unsigned",
                    "not",
                    "null",
                    "auto_increment",
                    "unique",
                ])
            } else {
                None
            };
            if let Some(parts) = canonical {
                for (pos, part) in parts.iter().enumerate() {
                    if pos > 0 {
                        out.push(TokenWithSpan {
                            token: Token::Whitespace(Whitespace::Space),
                            span: token.span,
                        });
                    }
                    out.push(replacement_word(part, &token));
                }
                continue;
            }
        }
        out.push(token);
    }

    // MySQL `UNSIGNED INT` / `SIGNED INT` → `UNSIGNED|SIGNED INTEGER`.
    let tokens = out;
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    while i < tokens.len() {
        if matches!(
            &tokens[i].token,
            Token::Word(word)
                if word.quote_style.is_none()
                    && (word.value.eq_ignore_ascii_case("unsigned")
                        || word.value.eq_ignore_ascii_case("signed"))
        ) {
            let next = next_token_after_plain_space(&tokens, i + 1);
            if next > i + 1
                && tokens
                    .get(next)
                    .is_some_and(|t| token_is_unquoted_word(&t.token, "int"))
            {
                out.push(tokens[i].clone());
                out.extend(tokens[i + 1..next].iter().cloned());
                out.push(replacement_word("integer", &tokens[next]));
                i = next + 1;
                continue;
            }
        }
        out.push(tokens[i].clone());
        i += 1;
    }

    // MySQL `NATIONAL CHAR[(n)]` / `NATIONAL CHARACTER [VARYING]` /
    // `NATIONAL VARCHAR[(n)]` → `CHAR` / `VARCHAR`.
    let tokens = out;
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    while i < tokens.len() {
        if token_is_unquoted_word(&tokens[i].token, "national") {
            let j = next_token_after_plain_space(&tokens, i + 1);
            let matched = tokens.get(j).and_then(|token| {
                if token_is_unquoted_word(&token.token, "character")
                    || token_is_unquoted_word(&token.token, "char")
                {
                    let after = next_token_after_plain_space(&tokens, j + 1);
                    if tokens
                        .get(after)
                        .is_some_and(|t| token_is_unquoted_word(&t.token, "varying"))
                    {
                        Some((after, "varchar"))
                    } else {
                        Some((j, "char"))
                    }
                } else if token_is_unquoted_word(&token.token, "varchar") {
                    Some((j, "varchar"))
                } else {
                    None
                }
            });
            if let Some((last, canonical)) = matched {
                out.push(replacement_word(canonical, &tokens[i]));
                i = last + 1;
                continue;
            }
        }
        out.push(tokens[i].clone());
        i += 1;
    }

    // TiDB `REAL(M,D)` is `DOUBLE(M,D)`.
    let tokens = out;
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    while i < tokens.len() {
        if token_is_unquoted_word(&tokens[i].token, "real") {
            let j = next_token_after_plain_space(&tokens, i + 1);
            if matches!(tokens.get(j).map(|token| &token.token), Some(Token::LParen)) {
                out.push(replacement_word("double", &tokens[i]));
                i = j;
                continue;
            }
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    out
}

fn next_non_trivia_token(tokens: &[TokenWithSpan], mut index: usize) -> usize {
    while tokens
        .get(index)
        .is_some_and(|token| matches!(token.token, Token::Whitespace(_)))
    {
        index += 1;
    }
    index
}

fn space_token(span: sqlparser::tokenizer::Span) -> TokenWithSpan {
    TokenWithSpan {
        token: Token::Whitespace(Whitespace::Space),
        span,
    }
}

/// MySQL `DELETE t1.*, t2.* FROM …`: sqlparser's delete target list only
/// accepts table names, so strip the wildcard suffix from the target list.
fn strip_delete_star_targets_tokens(tokens: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut delete_targets = false;
    let mut depth = 0i32;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            delete_targets = false;
            depth = 0;
            out.push(token.clone());
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            if token_is_unquoted_word(&token.token, "DELETE") {
                delete_targets = true;
                depth = 0;
            }
        }
        if delete_targets {
            match &token.token {
                Token::LParen => depth += 1,
                Token::RParen => depth = (depth - 1).max(0),
                _ => {}
            }
            if depth == 0 && token_is_unquoted_word(&token.token, "FROM") {
                delete_targets = false;
            } else if depth == 0
                && matches!(token.token, Token::Period)
                && tokens
                    .get(i + 1)
                    .is_some_and(|next| matches!(next.token, Token::Mul))
            {
                i += 2;
                continue;
            }
        }
        out.push(token.clone());
        i += 1;
    }
    out
}

/// MySQL `LOCK IN SHARE MODE` is the same shared lock as `FOR SHARE`.
fn normalize_lock_in_share_mode_tokens(tokens: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    while i < tokens.len() {
        if token_is_unquoted_word(&tokens[i].token, "LOCK") {
            let in_index = next_non_trivia_token(&tokens, i + 1);
            if tokens
                .get(in_index)
                .is_some_and(|token| token_is_unquoted_word(&token.token, "IN"))
            {
                let share_index = next_non_trivia_token(&tokens, in_index + 1);
                if tokens
                    .get(share_index)
                    .is_some_and(|token| token_is_unquoted_word(&token.token, "SHARE"))
                {
                    let mode_index = next_non_trivia_token(&tokens, share_index + 1);
                    if tokens
                        .get(mode_index)
                        .is_some_and(|token| token_is_unquoted_word(&token.token, "MODE"))
                    {
                        let span = tokens[i].span;
                        out.push(replacement_word("FOR", &tokens[i]));
                        out.push(space_token(span));
                        out.push(replacement_word("SHARE", &tokens[i]));
                        i = mode_index + 1;
                        continue;
                    }
                }
            }
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    out
}

/// TiDB `GROUP BY expr ASC|DESC` is a no-op; drop the ordering keyword from
/// each group item and report whether any was seen.
fn normalize_group_by_order_tokens(tokens: Vec<TokenWithSpan>) -> (Vec<TokenWithSpan>, bool) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut depth = 0usize;
    let mut group_by: Option<usize> = None;
    let mut saw_group = false;
    let mut seen = false;
    for token in tokens {
        match &token.token {
            Token::LParen => {
                depth += 1;
                out.push(token);
                continue;
            }
            Token::RParen => {
                depth = depth.saturating_sub(1);
                if group_by.is_some_and(|start| depth < start) {
                    group_by = None;
                }
                out.push(token);
                continue;
            }
            Token::Whitespace(_) => {
                out.push(token);
                continue;
            }
            _ => {}
        }
        let mut drop_token = false;
        if let Token::Word(word) = &token.token
            && word.quote_style.is_none()
        {
            let upper = word.value.to_ascii_uppercase();
            if let Some(start_depth) = group_by
                && depth == start_depth
            {
                if upper == "ASC" || upper == "DESC" {
                    seen = true;
                    drop_token = true;
                } else if matches!(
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
            if !drop_token {
                if upper == "GROUP" {
                    saw_group = true;
                } else if upper == "BY" && saw_group {
                    saw_group = false;
                    group_by = Some(depth);
                } else {
                    saw_group = false;
                }
            }
        }
        if !drop_token {
            out.push(token);
        }
    }
    (out, seen)
}

/// TiDB `TABLESAMPLE`: canonicalize every form to `TABLESAMPLE ROW(<marker>
/// ROWS)` where `0` marks `REGIONS()` and `1` marks any other method.
fn normalize_tablesample_tokens(tokens: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let mut out = Vec::with_capacity(tokens.len() + 8);
    let mut i = 0usize;
    while i < tokens.len() {
        if token_is_unquoted_word(&tokens[i].token, "TABLESAMPLE") {
            let after = next_non_trivia_token(&tokens, i + 1);
            let mut regions = false;
            let mut end = i + 1;
            if tokens
                .get(after)
                .is_some_and(|token| token_is_unquoted_word(&token.token, "REGIONS"))
            {
                let open = next_non_trivia_token(&tokens, after + 1);
                if matches!(tokens.get(open).map(|t| &t.token), Some(Token::LParen)) {
                    let close = next_non_trivia_token(&tokens, open + 1);
                    if matches!(tokens.get(close).map(|t| &t.token), Some(Token::RParen)) {
                        regions = true;
                        end = close + 1;
                    }
                }
            }
            if !regions {
                let mut k = after;
                if matches!(
                    tokens.get(k).map(|t| &t.token),
                    Some(Token::Word(word))
                        if word.quote_style.is_none()
                            && word
                                .value
                                .starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                ) {
                    k = next_non_trivia_token(&tokens, k + 1);
                }
                if matches!(tokens.get(k).map(|t| &t.token), Some(Token::LParen)) {
                    let mut depth = 0i32;
                    let mut pos = k;
                    let mut closed = false;
                    while pos < tokens.len() {
                        match &tokens[pos].token {
                            Token::LParen => depth += 1,
                            Token::RParen => {
                                depth -= 1;
                                if depth == 0 {
                                    pos += 1;
                                    closed = true;
                                    break;
                                }
                            }
                            Token::SemiColon => break,
                            _ => {}
                        }
                        pos += 1;
                    }
                    end = if closed { pos } else { k };
                } else {
                    end = k;
                }
            }
            let span = tokens[i].span;
            out.push(replacement_word("TABLESAMPLE", &tokens[i]));
            out.push(space_token(span));
            out.push(replacement_word("ROW", &tokens[i]));
            out.push(TokenWithSpan {
                token: Token::LParen,
                span,
            });
            out.push(TokenWithSpan {
                token: Token::Number(if regions { "0" } else { "1" }.to_string(), false),
                span,
            });
            out.push(space_token(span));
            out.push(replacement_word("ROWS", &tokens[i]));
            out.push(TokenWithSpan {
                token: Token::RParen,
                span,
            });
            i = end;
            continue;
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    out
}

fn ident_tail_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || !ch.is_ascii()
}

/// MySQL `\N` (outside strings) is the NULL literal; sqlparser rejects it.
fn normalize_backslash_null_tokens(tokens: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    while i < tokens.len() {
        if matches!(tokens[i].token, Token::Backslash) {
            let next_is_null = matches!(
                tokens.get(i + 1).map(|t| &t.token),
                Some(Token::Word(word))
                    if word.quote_style.is_none()
                        && (word.value == "N" || word.value == "n")
            );
            let prev_ident = i
                .checked_sub(1)
                .and_then(|prev| tokens.get(prev))
                .is_some_and(|prev| match &prev.token {
                    Token::Whitespace(_) => false,
                    Token::Word(word) => {
                        word.quote_style.is_none()
                            && word.value.chars().last().is_some_and(ident_tail_char)
                    }
                    Token::Number(number, _) => number.chars().last().is_some_and(ident_tail_char),
                    _ => false,
                });
            if next_is_null && !prev_ident {
                out.push(replacement_word("NULL", &tokens[i]));
                i += 2;
                continue;
            }
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    out
}

/// Structured override applied to a `SHOW` statement lowered from a
/// canonicalized `SHOW TABLES` stub (sqlparser lacks native variants for many
/// TiDB/MySQL SHOW forms). Pattern/filter parsed from trailing tokens stay on
/// the lower `ShowStmt`; the fields here replace the stub's placeholder data.
#[derive(Clone, Debug)]
pub(crate) struct ShowOverride {
    pub kind: ShowStmtKind,
    pub db_name: Option<String>,
    pub table: Option<TableName>,
    pub column: Option<String>,
    pub user: Option<UserIdentity>,
    pub using_roles: Vec<UserIdentity>,
}

impl ShowOverride {
    fn of_kind(kind: ShowStmtKind) -> Self {
        Self {
            kind,
            db_name: None,
            table: None,
            column: None,
            user: None,
            using_roles: Vec::new(),
        }
    }

    fn with_db_name(mut self, db_name: Option<String>) -> Self {
        self.db_name = db_name;
        self
    }

    fn with_table(mut self, table: TableName) -> Self {
        self.table = Some(table);
        self
    }

    fn with_column(mut self, column: String) -> Self {
        self.column = Some(column);
        self
    }

    fn with_user(mut self, user: Option<UserIdentity>) -> Self {
        self.user = user;
        self
    }

    fn with_using_roles(mut self, using_roles: Vec<UserIdentity>) -> Self {
        self.using_roles = using_roles;
        self
    }
}

/// `SHOW <name>` forms that sqlparser has no dedicated statement variant for;
/// keyword, extra trailing keyword (if two-word) and the real `ShowStmtKind`
/// carried out-of-band to lowering.
const SHOW_CATALOG_FORMS: &[(&str, Option<&str>, ShowStmtKind)] = &[
    ("ENGINES", None, ShowStmtKind::Engines),
    ("MASTER", Some("STATUS"), ShowStmtKind::MasterStatus),
    ("PRIVILEGES", None, ShowStmtKind::Privileges),
    ("BINDINGS", None, ShowStmtKind::Bindings),
    ("WARNINGS", None, ShowStmtKind::Warnings),
    ("ERRORS", None, ShowStmtKind::Errors),
    ("BUILTINS", None, ShowStmtKind::Builtins),
    ("TABLE", Some("STATUS"), ShowStmtKind::TableStatus),
    ("STATS_TOPN", None, ShowStmtKind::StatsTopN),
    ("STATS_BUCKETS", None, ShowStmtKind::StatsBuckets),
    ("STATS_HISTOGRAMS", None, ShowStmtKind::StatsHistograms),
];

/// TiDB accepts `ALTER TABLE … DROP KEY name` as a synonym for `DROP INDEX`.
/// sqlparser only parses `DROP INDEX`, so normalize the two-word operation
/// inside `ALTER` statements on the token stream.
fn normalize_alter_drop_key_tokens(tokens: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut in_alter = false;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            in_alter = false;
            out.push(token.clone());
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            in_alter = token_is_unquoted_word(&token.token, "ALTER");
        }
        if in_alter
            && token_is_unquoted_word(&token.token, "DROP")
            && let key_index = next_non_trivia_token(&tokens, i + 1)
            && key_index > i + 1
            && tokens
                .get(key_index)
                .is_some_and(|next| token_is_unquoted_word(&next.token, "KEY"))
        {
            out.push(token.clone());
            out.extend(tokens[i + 1..key_index].iter().cloned());
            out.push(replacement_word("INDEX", &tokens[key_index]));
            i = key_index + 1;
            continue;
        }
        out.push(token.clone());
        i += 1;
    }
    out
}

/// TiDB `SHOW <name>` statements that sqlparser cannot parse (`SHOW ENGINES`,
/// `SHOW MASTER STATUS`, `SHOW WARNINGS`, `SHOW TABLE STATUS`, `SHOW
/// STATS_*`, …): canonicalize them to a plain `SHOW TABLES` (keeping any
/// trailing `LIKE`/`WHERE`/`LIMIT` filter tokens) and carry the real
/// `ShowStmtKind` out-of-band keyed by statement ordinal.
fn normalize_show_catalog_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, Vec<(usize, ShowOverride)>) {
    let mut out = Vec::with_capacity(tokens.len() + 4);
    let mut kinds = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut stmt_index = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            out.push(token.clone());
            i += 1;
            continue;
        }
        let is_start = at_statement_start;
        if is_start {
            at_statement_start = false;
            let current_index = stmt_index;
            stmt_index += 1;
            if token_is_unquoted_word(&token.token, "SHOW") {
                let after = next_non_trivia_token(&tokens, i + 1);
                let mut matched = None;
                for (head, tail, kind) in SHOW_CATALOG_FORMS {
                    if !tokens
                        .get(after)
                        .is_some_and(|next| token_is_unquoted_word(&next.token, head))
                    {
                        continue;
                    }
                    if let Some(tail) = tail {
                        let second = next_non_trivia_token(&tokens, after + 1);
                        if tokens
                            .get(second)
                            .is_some_and(|next| token_is_unquoted_word(&next.token, tail))
                        {
                            matched = Some((second, *kind));
                            break;
                        }
                    } else {
                        matched = Some((after, *kind));
                        break;
                    }
                }
                if let Some((last, kind)) = matched {
                    kinds.push((current_index, ShowOverride::of_kind(kind)));
                    out.push(token.clone());
                    out.push(space_token(token.span));
                    out.push(replacement_word("TABLES", token));
                    i = last + 1;
                    continue;
                }
            }
        }
        out.push(token.clone());
        i += 1;
    }
    (out, kinds)
}

/// Keywords that begin a statement, so `EXPLAIN <kw>` is never a table name.
pub(crate) fn starts_statement(word: &str) -> bool {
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

/// `SHOW CREATE DATABASE|SCHEMA <name>`, `SHOW OPEN TABLES`, `SHOW TABLE
/// <tbl> NEXT_ROW_ID` and `SHOW INDEX|INDEXES|KEYS [FROM|IN] [db.]<table>` —
/// sqlparser has no matching SHOW statements, so normalize them to a plain
/// `SHOW TABLES` stub and carry a structured `ShowOverride` per statement.
fn normalize_show_extended_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, Vec<(usize, ShowOverride)>) {
    let mut out = Vec::with_capacity(tokens.len() + 8);
    let mut overrides = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut stmt_index = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            out.push(token.clone());
            i += 1;
            continue;
        }
        let is_start = at_statement_start;
        at_statement_start = false;
        let current_index = if is_start {
            let idx = stmt_index;
            stmt_index += 1;
            idx
        } else {
            0
        };
        if is_start && token_is_unquoted_word(&token.token, "SHOW") {
            let op = next_non_trivia_token(&tokens, i + 1);
            let create_pos = next_non_trivia_token(&tokens, op + 1);
            if tokens
                .get(op)
                .is_some_and(|t| token_is_unquoted_word(&t.token, "CREATE"))
                && tokens.get(create_pos).is_some_and(|t| {
                    token_is_unquoted_word(&t.token, "DATABASE")
                        || token_is_unquoted_word(&t.token, "SCHEMA")
                })
            {
                let name_pos = next_non_trivia_token(&tokens, create_pos + 1);
                if let Some(name) = tokens
                    .get(name_pos)
                    .and_then(|t| token_ident_value(&t.token))
                    && !name.is_empty()
                {
                    out.push(replacement_word("SHOW", token));
                    out.push(space_token(token.span));
                    out.push(replacement_word("TABLES", &tokens[op]));
                    overrides.push((
                        current_index,
                        ShowOverride::of_kind(ShowStmtKind::CreateDatabase)
                            .with_db_name(Some(name)),
                    ));
                    i = name_pos + 1;
                    continue;
                }
            }
            if tokens
                .get(op)
                .is_some_and(|t| token_is_unquoted_word(&t.token, "OPEN"))
            {
                let tables_pos = next_non_trivia_token(&tokens, op + 1);
                if tokens
                    .get(tables_pos)
                    .is_some_and(|t| token_is_unquoted_word(&t.token, "TABLES"))
                {
                    let mut last = tables_pos;
                    let mut db: Option<String> = None;
                    let after = next_non_trivia_token(&tokens, tables_pos + 1);
                    if tokens.get(after).is_some_and(|t| {
                        token_is_unquoted_word(&t.token, "FROM")
                            || token_is_unquoted_word(&t.token, "IN")
                    }) {
                        let name_pos = next_non_trivia_token(&tokens, after + 1);
                        if let Some(name) = tokens
                            .get(name_pos)
                            .and_then(|t| token_ident_value(&t.token))
                            && !name.is_empty()
                        {
                            db = Some(name);
                            last = name_pos;
                        }
                    }
                    out.push(replacement_word("SHOW", token));
                    out.push(space_token(token.span));
                    out.push(replacement_word("TABLES", &tokens[op]));
                    overrides.push((
                        current_index,
                        ShowOverride::of_kind(ShowStmtKind::OpenTables).with_db_name(db),
                    ));
                    i = last + 1;
                    continue;
                }
            }
            if tokens
                .get(op)
                .is_some_and(|t| token_is_unquoted_word(&t.token, "TABLE"))
            {
                let first_pos = next_non_trivia_token(&tokens, op + 1);
                let first = tokens
                    .get(first_pos)
                    .and_then(|t| token_ident_value(&t.token))
                    .filter(|name| !name.is_empty());
                if let Some(first) = first {
                    let mut table = first;
                    let mut db: Option<String> = None;
                    let mut last = first_pos;
                    let dot = next_non_trivia_token(&tokens, first_pos + 1);
                    if matches!(tokens.get(dot).map(|t| &t.token), Some(Token::Period)) {
                        let second_pos = next_non_trivia_token(&tokens, dot + 1);
                        if let Some(second) = tokens
                            .get(second_pos)
                            .and_then(|t| token_ident_value(&t.token))
                            .filter(|name| !name.is_empty())
                        {
                            db = Some(table);
                            table = second;
                            last = second_pos;
                        }
                    }
                    let next_row_id = next_non_trivia_token(&tokens, last + 1);
                    if tokens
                        .get(next_row_id)
                        .is_some_and(|t| token_is_unquoted_word(&t.token, "NEXT_ROW_ID"))
                    {
                        out.push(replacement_word("SHOW", token));
                        out.push(space_token(token.span));
                        out.push(replacement_word("TABLES", &tokens[op]));
                        overrides.push((
                            current_index,
                            ShowOverride::of_kind(ShowStmtKind::NextRowId)
                                .with_table(TableName::new(db, table)),
                        ));
                        i = next_row_id + 1;
                        continue;
                    }
                }
            }
            let is_index = tokens.get(op).is_some_and(|t| {
                token_is_unquoted_word(&t.token, "INDEX")
                    || token_is_unquoted_word(&t.token, "INDEXES")
                    || token_is_unquoted_word(&t.token, "KEYS")
            });
            if is_index {
                let after_op = next_non_trivia_token(&tokens, op + 1);
                let target_pos = if tokens.get(after_op).is_some_and(|t| {
                    token_is_unquoted_word(&t.token, "FROM")
                        || token_is_unquoted_word(&t.token, "IN")
                }) {
                    next_non_trivia_token(&tokens, after_op + 1)
                } else {
                    after_op
                };
                if let Some(first) = tokens
                    .get(target_pos)
                    .and_then(|t| token_ident_value(&t.token))
                    && !first.is_empty()
                {
                    let mut db: Option<String> = None;
                    let mut name = first;
                    let mut last = target_pos;
                    let dot = next_non_trivia_token(&tokens, target_pos + 1);
                    if matches!(tokens.get(dot).map(|t| &t.token), Some(Token::Period)) {
                        let second_pos = next_non_trivia_token(&tokens, dot + 1);
                        match tokens
                            .get(second_pos)
                            .and_then(|t| token_ident_value(&t.token))
                        {
                            Some(second) if !second.is_empty() => {
                                db = Some(name);
                                name = second;
                                last = second_pos;
                            }
                            _ => {
                                out.push(token.clone());
                                i += 1;
                                continue;
                            }
                        }
                    }
                    out.push(replacement_word("SHOW", token));
                    out.push(space_token(token.span));
                    out.push(replacement_word("TABLES", &tokens[op]));
                    overrides.push((
                        current_index,
                        ShowOverride::of_kind(ShowStmtKind::Index)
                            .with_table(TableName::new(db, name)),
                    ));
                    i = last + 1;
                    continue;
                }
            }
        }
        out.push(token.clone());
        i += 1;
    }
    (out, overrides)
}

/// `EXPLAIN|DESC|DESCRIBE <table[.db]> <column>` at statement end: TiDB treats
/// it as `SHOW COLUMNS` filtered to one column. Normalize to a plain
/// `SHOW TABLES` stub plus a `ShowOverride` carrying table and column.
fn normalize_describe_column_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, Vec<(usize, ShowOverride)>) {
    let ident_at = |pos: usize| -> Option<String> {
        let token = tokens.get(pos)?;
        let value = token_ident_value(&token.token)?;
        if value.is_empty() { None } else { Some(value) }
    };
    let mut out = Vec::with_capacity(tokens.len() + 8);
    let mut overrides = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut stmt_index = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            out.push(token.clone());
            i += 1;
            continue;
        }
        let is_start = at_statement_start;
        at_statement_start = false;
        let current_index = if is_start {
            let idx = stmt_index;
            stmt_index += 1;
            idx
        } else {
            0
        };
        let is_describe_kw = is_start
            && (token_is_unquoted_word(&token.token, "EXPLAIN")
                || token_is_unquoted_word(&token.token, "DESCRIBE")
                || token_is_unquoted_word(&token.token, "DESC"));
        if is_describe_kw {
            let first_pos = next_non_trivia_token(&tokens, i + 1);
            let table = ident_at(first_pos)
                .filter(|first| !first.as_bytes()[0].is_ascii_digit() && !starts_statement(first));
            if let Some(first) = table {
                let mut db: Option<String> = None;
                let mut table = first;
                let mut after = first_pos;
                let dot_pos = next_non_trivia_token(&tokens, first_pos + 1);
                if matches!(tokens.get(dot_pos).map(|t| &t.token), Some(Token::Period)) {
                    let second_pos = next_non_trivia_token(&tokens, dot_pos + 1);
                    if let Some(second) = ident_at(second_pos) {
                        db = Some(table);
                        table = second;
                        after = second_pos;
                    } else {
                        out.push(token.clone());
                        i += 1;
                        continue;
                    }
                }
                let column_pos = next_non_trivia_token(&tokens, after + 1);
                let column =
                    ident_at(column_pos).filter(|column| !column.as_bytes()[0].is_ascii_digit());
                let tail = next_non_trivia_token(&tokens, column_pos + 1);
                let tail_ok =
                    tail >= tokens.len() || matches!(tokens[tail].token, Token::SemiColon);
                if let Some(column) = column
                    && tail_ok
                {
                    out.push(replacement_word("SHOW", token));
                    out.push(space_token(token.span));
                    out.push(replacement_word("TABLES", token));
                    overrides.push((
                        current_index,
                        ShowOverride::of_kind(ShowStmtKind::Columns)
                            .with_table(TableName::new(db, table))
                            .with_column(column),
                    ));
                    i = column_pos + 1;
                    continue;
                }
            }
        }
        out.push(token.clone());
        i += 1;
    }
    (out, overrides)
}

/// Emit one expanded `ADD [COLUMN] <definition>` part of a parenthesized
/// `ALTER TABLE … ADD COLUMN (…)` list.
fn push_add_column_part(
    out: &mut Vec<TokenWithSpan>,
    part: &[TokenWithSpan],
    add_token: &TokenWithSpan,
    column_token: &TokenWithSpan,
    index_def: bool,
) {
    out.push(replacement_word("ADD", add_token));
    out.push(space_token(add_token.span));
    if !index_def {
        out.push(replacement_word("COLUMN", column_token));
        out.push(space_token(add_token.span));
    }
    out.extend(part.iter().cloned());
}

/// MySQL `ALTER TABLE t ADD COLUMN (c1 def, c2 def)` and `ADD COLUMN IF NOT
/// EXISTS …`: sqlparser only knows the single-column form and its MySQL dialect
/// drops `IF NOT EXISTS`. Normalize both on the token stream:
/// - expand a parenthesized definition list into one `ADD COLUMN`/`ADD` per
///   definition;
/// - drop `IF NOT EXISTS` from `ADD COLUMN IF NOT EXISTS <def>`, recording the
///   `(statement ordinal, operation ordinal)` out-of-band so lowering restores
///   the flag without rewriting the column name.
fn normalize_alter_add_columns_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, Vec<(usize, usize)>) {
    const INDEX_DEFS: &[&str] = &[
        "INDEX",
        "KEY",
        "UNIQUE",
        "PRIMARY",
        "FULLTEXT",
        "SPATIAL",
        "CONSTRAINT",
        "FOREIGN",
        "CHECK",
    ];
    let mut out = Vec::with_capacity(tokens.len() + 16);
    let mut if_not_exists_ops = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut in_alter = false;
    let mut stmt_index = 0usize;
    let mut current_index = 0usize;
    let mut spec_index = 0usize;
    let mut paren_depth = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            in_alter = false;
            spec_index = 0;
            paren_depth = 0;
            out.push(token.clone());
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            current_index = stmt_index;
            stmt_index += 1;
            in_alter = token_is_unquoted_word(&token.token, "ALTER");
        }
        match token.token {
            Token::Comma if paren_depth == 0 => spec_index += 1,
            Token::LParen => paren_depth += 1,
            Token::RParen => paren_depth = paren_depth.saturating_sub(1),
            _ => {}
        }
        if !in_alter || !token_is_unquoted_word(&token.token, "ADD") {
            out.push(token.clone());
            i += 1;
            continue;
        }
        let after_add = next_non_trivia_token(&tokens, i + 1);
        if !tokens
            .get(after_add)
            .is_some_and(|t| token_is_unquoted_word(&t.token, "COLUMN"))
        {
            out.push(token.clone());
            i += 1;
            continue;
        }
        let mut open = next_non_trivia_token(&tokens, after_add + 1);
        let mut if_not_exists = false;
        if tokens
            .get(open)
            .is_some_and(|t| token_is_unquoted_word(&t.token, "IF"))
        {
            let not = next_non_trivia_token(&tokens, open + 1);
            if tokens
                .get(not)
                .is_some_and(|t| token_is_unquoted_word(&t.token, "NOT"))
            {
                let exists = next_non_trivia_token(&tokens, not + 1);
                if tokens
                    .get(exists)
                    .is_some_and(|t| token_is_unquoted_word(&t.token, "EXISTS"))
                {
                    if_not_exists = true;
                    open = next_non_trivia_token(&tokens, exists + 1);
                }
            }
        }
        if tokens
            .get(open)
            .is_some_and(|t| matches!(t.token, Token::LParen))
        {
            let mut depth = 0usize;
            let mut close = None;
            let mut j = open;
            while j < tokens.len() {
                match tokens[j].token {
                    Token::LParen => depth += 1,
                    Token::RParen => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            close = Some(j);
                            break;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            let Some(close) = close else {
                out.push(token.clone());
                i += 1;
                continue;
            };
            let body = &tokens[open + 1..close];
            let mut parts: Vec<&[TokenWithSpan]> = Vec::new();
            let mut start = 0usize;
            depth = 0;
            for (k, part_token) in body.iter().enumerate() {
                match part_token.token {
                    Token::LParen => depth += 1,
                    Token::RParen => depth = depth.saturating_sub(1),
                    Token::Comma if depth == 0 => {
                        parts.push(&body[start..k]);
                        start = k + 1;
                    }
                    _ => {}
                }
            }
            parts.push(&body[start..]);
            for (pos, part) in parts.iter().enumerate() {
                if pos > 0 {
                    out.push(TokenWithSpan {
                        token: Token::Comma,
                        span: token.span,
                    });
                    out.push(space_token(token.span));
                }
                let first = part
                    .iter()
                    .position(|t| !matches!(t.token, Token::Whitespace(_)));
                let index_def = first.is_some_and(|idx| match &part[idx].token {
                    Token::Word(word) if word.quote_style.is_none() => INDEX_DEFS
                        .iter()
                        .any(|kw| word.value.eq_ignore_ascii_case(kw)),
                    _ => false,
                });
                if if_not_exists && !index_def {
                    if_not_exists_ops.push((current_index, spec_index + pos));
                }
                push_add_column_part(&mut out, part, token, &tokens[after_add], index_def);
            }
            spec_index += parts.len().saturating_sub(1);
            i = close + 1;
            continue;
        }
        if if_not_exists
            && tokens
                .get(open)
                .is_some_and(|t| token_ident_value(&t.token).is_some())
        {
            if_not_exists_ops.push((current_index, spec_index));
            out.push(replacement_word("ADD", token));
            out.push(space_token(token.span));
            out.push(replacement_word("COLUMN", &tokens[after_add]));
            out.push(space_token(token.span));
            out.push(tokens[open].clone());
            i = open + 1;
            continue;
        }
        out.push(token.clone());
        i += 1;
    }
    (out, if_not_exists_ops)
}

/// Push the tokens spelling `SELECT * FROM` using `span` on synthesized tokens.
fn push_select_star_from(out: &mut Vec<TokenWithSpan>, span: sqlparser::tokenizer::Span) {
    out.push(TokenWithSpan {
        token: Token::make_word("SELECT", None),
        span,
    });
    out.push(space_token(span));
    out.push(TokenWithSpan {
        token: Token::Mul,
        span,
    });
    out.push(space_token(span));
    out.push(TokenWithSpan {
        token: Token::make_word("FROM", None),
        span,
    });
}

/// True when `token` can begin the table name after a `TABLE` query expression.
fn token_starts_table_name(token: &Token) -> bool {
    match token {
        Token::Word(word) => {
            word.quote_style == Some('`')
                || (word.quote_style.is_none()
                    && word
                        .value
                        .as_bytes()
                        .first()
                        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_'))
        }
        _ => false,
    }
}

/// MySQL `TABLE t` is a synonym for `SELECT * FROM t` (and `EXPLAIN|DESC|
/// DESCRIBE TABLE t` explain that select). The query-expression form can also
/// appear inside a CTE body, a parenthesized query, a set operation, or after
/// another query expression. Normalize on the token stream so strings,
/// comments, and DDL `… TABLE t` definitions are left untouched.
fn normalize_table_statement_tokens(tokens: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let mut out = Vec::with_capacity(tokens.len() + 16);
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut statement_starts_with_alter = false;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            statement_starts_with_alter = false;
            out.push(token.clone());
            i += 1;
            continue;
        }
        if at_statement_start {
            let is_explain_form = token_is_unquoted_word(&token.token, "EXPLAIN")
                || token_is_unquoted_word(&token.token, "DESCRIBE")
                || token_is_unquoted_word(&token.token, "DESC");
            if is_explain_form {
                let table_pos = next_non_trivia_token(&tokens, i + 1);
                if tokens
                    .get(table_pos)
                    .is_some_and(|t| token_is_unquoted_word(&t.token, "TABLE"))
                {
                    out.push(replacement_word("EXPLAIN", token));
                    out.push(space_token(token.span));
                    push_select_star_from(&mut out, token.span);
                    i = table_pos + 1;
                    at_statement_start = false;
                    statement_starts_with_alter = false;
                    continue;
                }
            }
            if token_is_unquoted_word(&token.token, "TABLE") {
                push_select_star_from(&mut out, token.span);
                i += 1;
                at_statement_start = false;
                statement_starts_with_alter = false;
                continue;
            }
            statement_starts_with_alter = token_is_unquoted_word(&token.token, "ALTER");
            at_statement_start = false;
            out.push(token.clone());
            i += 1;
            continue;
        }
        // Query-expression `TABLE t` inside a CTE body, parenthesized query
        // (`FROM (TABLE t) x`), set operation, or after another query
        // expression (`WITH c AS (TABLE t) TABLE c`).
        if token_is_unquoted_word(&token.token, "TABLE") {
            let prev = out
                .iter()
                .rev()
                .find(|t| !matches!(t.token, Token::Whitespace(_)));
            let prev_is_open = prev
                .is_some_and(|t| matches!(t.token, Token::LParen | Token::RParen | Token::Comma));
            let prev_is_query_kw = prev.is_some_and(|t| match &t.token {
                Token::Word(word) => {
                    ["AS", "UNION", "ALL"]
                        .iter()
                        .any(|kw| word.value.eq_ignore_ascii_case(kw))
                        || (word.value.eq_ignore_ascii_case("WITH") && !statement_starts_with_alter)
                }
                _ => false,
            });
            let next_pos = next_non_trivia_token(&tokens, i + 1);
            let next_ok = tokens
                .get(next_pos)
                .is_some_and(|t| token_starts_table_name(&t.token));
            if (prev_is_open || prev_is_query_kw) && next_ok {
                push_select_star_from(&mut out, token.span);
                i += 1;
                continue;
            }
        }
        out.push(token.clone());
        i += 1;
    }
    out
}

/// `(statement ordinal, clause ordinal, targets)` for `FOR ... OF` clauses;
/// single-target clauses record `None`.
type LockOfOverrides = Vec<(usize, usize, Option<Vec<String>>)>;

/// `FOR UPDATE|SHARE OF t1, t2`: sqlparser only accepts a single object name
/// after `OF`. Keep the first target natively and record the full target list
/// as `(statement ordinal, clause ordinal, targets)` for lowering. Single
/// targets record `None` so lowering falls back to its native spelling.
fn normalize_lock_of_list_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, LockOfOverrides) {
    fn parse_lock_ident(tokens: &[TokenWithSpan], index: usize) -> Option<(usize, String)> {
        let Token::Word(word) = &tokens.get(index)?.token else {
            return None;
        };
        let mut name = match word.quote_style {
            Some(_) => format!("`{}`", word.value.replace('`', "``")),
            None => word.value.clone(),
        };
        let mut end = index;
        loop {
            let dot = next_non_trivia_token(tokens, end + 1);
            if !matches!(tokens.get(dot).map(|t| &t.token), Some(Token::Period)) {
                break;
            }
            let next = next_non_trivia_token(tokens, dot + 1);
            let Some(Token::Word(part)) = tokens.get(next).map(|t| &t.token) else {
                break;
            };
            name.push('.');
            match part.quote_style {
                Some(_) => {
                    name.push('`');
                    name.push_str(&part.value.replace('`', "``"));
                    name.push('`');
                }
                None => name.push_str(&part.value),
            }
            end = next;
        }
        Some((end, name))
    }

    let mut out = Vec::with_capacity(tokens.len());
    let mut overrides = Vec::new();
    let mut at_statement_start = true;
    let mut stmt_index = 0usize;
    let mut current_index = 0usize;
    let mut lock_of_index = 0usize;
    let mut i = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            out.push(token.clone());
            at_statement_start = true;
            lock_of_index = 0;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            current_index = stmt_index;
            stmt_index += 1;
            lock_of_index = 0;
        }
        if token_is_unquoted_word(&tokens[i].token, "FOR") {
            let kind = next_non_trivia_token(&tokens, i + 1);
            let of = next_non_trivia_token(&tokens, kind + 1);
            let is_lock_kind = tokens.get(kind).is_some_and(|t| {
                token_is_unquoted_word(&t.token, "UPDATE")
                    || token_is_unquoted_word(&t.token, "SHARE")
            });
            if is_lock_kind
                && tokens
                    .get(of)
                    .is_some_and(|t| token_is_unquoted_word(&t.token, "OF"))
            {
                let list_start = next_non_trivia_token(&tokens, of + 1);
                if let Some((first_end, first)) = parse_lock_ident(&tokens, list_start) {
                    let mut targets = vec![first];
                    let mut last_end = first_end;
                    loop {
                        let comma = next_non_trivia_token(&tokens, last_end + 1);
                        if !matches!(tokens.get(comma).map(|t| &t.token), Some(Token::Comma)) {
                            break;
                        }
                        let next = next_non_trivia_token(&tokens, comma + 1);
                        let Some((end, target)) = parse_lock_ident(&tokens, next) else {
                            break;
                        };
                        targets.push(target);
                        last_end = end;
                    }
                    if targets.len() > 1 {
                        overrides.push((current_index, lock_of_index, Some(targets)));
                        out.extend(tokens[i..=first_end].iter().cloned());
                        i = last_end + 1;
                        lock_of_index += 1;
                        continue;
                    }
                    overrides.push((current_index, lock_of_index, None));
                    lock_of_index += 1;
                }
            }
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    (out, overrides)
}

/// Identifier spelling carried by a `Word` or quoted-string token.
fn token_ident_value(token: &Token) -> Option<String> {
    match token {
        Token::Word(word) => Some(word.value.clone()),
        Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => Some(value.clone()),
        _ => None,
    }
}

/// Emit a plain `ALGORITHM = DEFAULT` placeholder operation for an
/// `ALTER TABLE` spec carried out-of-band in [`AlterSpecOverride`].
fn push_alter_spec_placeholder(out: &mut Vec<TokenWithSpan>, span: sqlparser::tokenizer::Span) {
    out.push(TokenWithSpan {
        token: Token::make_word("ALGORITHM", None),
        span,
    });
    out.push(space_token(span));
    out.push(TokenWithSpan {
        token: Token::Eq,
        span,
    });
    out.push(space_token(span));
    out.push(TokenWithSpan {
        token: Token::make_word("DEFAULT", None),
        span,
    });
}

/// Index of the last non-whitespace token before `index`, if any.
fn prev_non_trivia_token(tokens: &[TokenWithSpan], index: usize) -> Option<usize> {
    let mut j = index;
    while j > 0 {
        j -= 1;
        if !matches!(tokens[j].token, Token::Whitespace(_)) {
            return Some(j);
        }
    }
    None
}

/// Name of the CTE introduced just before an `AS` token: the identifier
/// before it, skipping a column list `cte(col, ...)`.
fn cte_name_before_token(tokens: &[TokenWithSpan], as_index: usize) -> Option<String> {
    let mut j = prev_non_trivia_token(tokens, as_index)?;
    if matches!(tokens[j].token, Token::RParen) {
        let mut depth = 0usize;
        loop {
            match tokens[j].token {
                Token::RParen => depth += 1,
                Token::LParen => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            j = prev_non_trivia_token(tokens, j)?;
        }
        j = prev_non_trivia_token(tokens, j)?;
    }
    let name = token_ident_value(&tokens[j].token)?;
    (!name.is_empty()).then_some(name)
}

/// sqlparser's MySQL dialect rejects CTE `AS MATERIALIZED|NOT MATERIALIZED`
/// hints; drop the modifier tokens and return the hints for lowering.
fn normalize_cte_materialized_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, Vec<(String, CteMaterialize)>) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut hints = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        if token_is_unquoted_word(&tokens[i].token, "AS") {
            let modifier = next_non_trivia_token(&tokens, i + 1);
            let hint = if tokens
                .get(modifier)
                .is_some_and(|t| token_is_unquoted_word(&t.token, "MATERIALIZED"))
            {
                Some((CteMaterialize::Materialized, modifier))
            } else if tokens
                .get(modifier)
                .is_some_and(|t| token_is_unquoted_word(&t.token, "NOT"))
            {
                let mat = next_non_trivia_token(&tokens, modifier + 1);
                tokens
                    .get(mat)
                    .is_some_and(|t| token_is_unquoted_word(&t.token, "MATERIALIZED"))
                    .then_some((CteMaterialize::NotMaterialized, mat))
            } else {
                None
            };
            if let Some((hint, last_modifier)) = hint {
                let paren = next_non_trivia_token(&tokens, last_modifier + 1);
                if matches!(tokens.get(paren).map(|t| &t.token), Some(Token::LParen)) {
                    if let Some(name) = cte_name_before_token(&tokens, i) {
                        hints.push((name, hint));
                    }
                    out.push(tokens[i].clone());
                    out.push(space_token(tokens[i].span));
                    i = paren;
                    continue;
                }
            }
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    (out, hints)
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

/// Value of `FORMAT [=] <value>`: a string literal's decoded text or an
/// unquoted word.
fn explain_format_value(token: &Token) -> Option<String> {
    match token {
        Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => Some(value.clone()),
        Token::Word(word) if word.quote_style.is_none() => Some(word.value.clone()),
        _ => None,
    }
}

/// `EXPLAIN|DESCRIBE|DESC [ANALYZE] FORMAT [=] <value>`: sqlparser only knows
/// row/text formats, so strip TiDB/MySQL formats it rejects (recording the
/// SealDB override) and normalize `JSON`/`GRAPHVIZ` spellings to the
/// keywords sqlparser parses. `DESC[RIBE]` without `FORMAT` stays a table
/// describe and is left untouched.
fn normalize_explain_format_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, Vec<Option<ExplainFormat>>) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut formats = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        let explain_kw = if token_is_unquoted_word(&token.token, "EXPLAIN") {
            Some(("EXPLAIN", false))
        } else if token_is_unquoted_word(&token.token, "DESCRIBE") {
            Some(("DESCRIBE", true))
        } else if token_is_unquoted_word(&token.token, "DESC") {
            Some(("DESC", true))
        } else {
            None
        };
        let Some((kw, is_desc_alias)) = explain_kw else {
            out.push(token.clone());
            i += 1;
            continue;
        };
        let after_kw = next_non_trivia_token(&tokens, i + 1);
        // `DESC[RIBE]` without FORMAT stays table describe — do not rewrite.
        if is_desc_alias
            && !tokens
                .get(after_kw)
                .is_some_and(|t| token_is_unquoted_word(&t.token, "FORMAT"))
        {
            out.push(token.clone());
            i += 1;
            continue;
        }
        // TiDB: DESC FORMAT=… SELECT → EXPLAIN FORMAT=…
        if kw == "EXPLAIN" {
            out.push(token.clone());
        } else {
            out.push(replacement_word("EXPLAIN", token));
        }
        let mut next = after_kw;
        if tokens
            .get(next)
            .is_some_and(|t| token_is_unquoted_word(&t.token, "ANALYZE"))
        {
            next = next_non_trivia_token(&tokens, next + 1);
        }
        if !tokens
            .get(next)
            .is_some_and(|t| token_is_unquoted_word(&t.token, "FORMAT"))
        {
            formats.push(None);
            i += 1;
            continue;
        }
        let fmt = next;
        let mut value = next_non_trivia_token(&tokens, fmt + 1);
        if matches!(tokens.get(value).map(|t| &t.token), Some(Token::Eq)) {
            value = next_non_trivia_token(&tokens, value + 1);
        }
        let value_text = tokens
            .get(value)
            .and_then(|t| explain_format_value(&t.token));
        match value_text.as_deref().map(map_explain_format_kw) {
            Some(ExplainFormatRewrite::Strip(override_fmt)) => {
                formats.push(override_fmt);
                // Drop everything between the keyword and the format value;
                // the surrounding whitespace tokens are kept as-is.
                out.extend_from_slice(&tokens[i + 1..fmt]);
                i = value + 1;
                continue;
            }
            Some(ExplainFormatRewrite::Keyword(keyword)) => {
                formats.push(None);
                out.extend_from_slice(&tokens[i + 1..fmt]);
                out.push(tokens[fmt].clone());
                out.push(space_token(tokens[value].span));
                out.push(replacement_word(keyword, &tokens[value]));
                i = value + 1;
                continue;
            }
            _ => {
                formats.push(None);
                i += 1;
                continue;
            }
        }
    }
    (out, formats)
}

/// `SHOW GRANTS [FOR user|CURRENT_USER] [USING role_list]`: sqlparser has no
/// grammar for it, so canonicalize to `SHOW TABLES` and carry the parsed
/// request as a `ShowOverride`.
fn normalize_show_grants_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, Vec<(usize, ShowOverride)>) {
    let mut out = Vec::with_capacity(tokens.len() + 4);
    let mut overrides = Vec::new();
    let mut at_statement_start = true;
    let mut i = 0usize;
    let mut stmt_index = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            out.push(token.clone());
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            let current_index = stmt_index;
            stmt_index += 1;
            if token_is_unquoted_word(&token.token, "SHOW") {
                let grants = next_non_trivia_token(&tokens, i + 1);
                if tokens
                    .get(grants)
                    .is_some_and(|t| token_is_unquoted_word(&t.token, "GRANTS"))
                    && let Some((user, using_roles, end)) =
                        show_grants_override_tokens(&tokens, grants + 1)
                {
                    out.push(replacement_word("SHOW", token));
                    out.push(space_token(token.span));
                    out.push(replacement_word("TABLES", &tokens[grants]));
                    overrides.push((
                        current_index,
                        ShowOverride::of_kind(ShowStmtKind::Grants)
                            .with_user(user)
                            .with_using_roles(using_roles),
                    ));
                    i = end;
                    continue;
                }
            }
        }
        out.push(token.clone());
        i += 1;
    }
    (out, overrides)
}

/// Parse the `FOR …` / `USING …` clauses following `GRANTS` into a structured
/// override and the token index after the statement prefix. `None` when an
/// identity cannot be read, leaving the statement to fail in the parser.
fn show_grants_override_tokens(
    tokens: &[TokenWithSpan],
    from: usize,
) -> Option<(Option<UserIdentity>, Vec<UserIdentity>, usize)> {
    let next = next_non_trivia_token(tokens, from);
    let (user, mut end) = if tokens
        .get(next)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "FOR"))
    {
        let after_for = next_non_trivia_token(tokens, next + 1);
        if tokens
            .get(after_for)
            .is_some_and(|t| token_is_unquoted_word(&t.token, "CURRENT_USER"))
        {
            let mut end = after_for + 1;
            let open = next_non_trivia_token(tokens, after_for + 1);
            if matches!(tokens.get(open).map(|t| &t.token), Some(Token::LParen)) {
                let close = next_non_trivia_token(tokens, open + 1);
                if matches!(tokens.get(close).map(|t| &t.token), Some(Token::RParen)) {
                    end = close + 1;
                }
            }
            // Empty identity = `CURRENT_USER()` (resolved to the caller at run time).
            (Some(UserIdentity::new("", "")), end)
        } else {
            let (user, host, after) = parse_user_identity_tokens(tokens, after_for)?;
            (Some(UserIdentity::new(user, host)), after)
        }
    } else {
        (None, from)
    };
    let mut using_roles = Vec::new();
    let using_at = next_non_trivia_token(tokens, end);
    if tokens
        .get(using_at)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "USING"))
    {
        let mut j = next_non_trivia_token(tokens, using_at + 1);
        loop {
            let (user, host, next) = parse_user_identity_tokens(tokens, j)?;
            using_roles.push(UserIdentity::new(user, host));
            j = next_non_trivia_token(tokens, next);
            if matches!(tokens.get(j).map(|t| &t.token), Some(Token::Comma)) {
                j = next_non_trivia_token(tokens, j + 1);
                continue;
            }
            break;
        }
        end = j;
    }
    Some((user, using_roles, end))
}

/// Read `user[@host]` from the token stream. The host defaults to `%`.
fn parse_user_identity_tokens(
    tokens: &[TokenWithSpan],
    from: usize,
) -> Option<(String, String, usize)> {
    let first = next_non_trivia_token(tokens, from);
    let (user, after_user) = parse_identity_part_tokens(tokens, first)?;
    let at = next_non_trivia_token(tokens, after_user);
    if matches!(tokens.get(at).map(|t| &t.token), Some(Token::AtSign)) {
        let host_idx = next_non_trivia_token(tokens, at + 1);
        let (host, end) = parse_identity_part_tokens(tokens, host_idx)?;
        return Some((user, host, end));
    }
    Some((user, "%".to_string(), after_user))
}

fn parse_identity_part_tokens(tokens: &[TokenWithSpan], index: usize) -> Option<(String, usize)> {
    match &tokens.get(index)?.token {
        Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => {
            Some((value.clone(), index + 1))
        }
        Token::Word(word) => Some((word.value.clone(), index + 1)),
        _ => None,
    }
}

/// `COMMENT "text"`: without `ANSI_QUOTES` MySQL reads `"text"` as a string,
/// while sqlparser's column/index/table option only takes a single-quoted
/// literal. Both quote styles are already distinct tokens, so only the literal
/// following an unquoted `COMMENT` is rewritten.
fn normalize_comment_double_quotes_tokens(tokens: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let mut out = tokens;
    let mut i = 0usize;
    while i < out.len() {
        if token_is_unquoted_word(&out[i].token, "COMMENT") {
            let next = next_non_trivia_token(&out, i + 1);
            let value = match out.get(next).map(|t| &t.token) {
                Some(Token::DoubleQuotedString(value)) => Some(value.clone()),
                _ => None,
            };
            if let Some(value) = value {
                let span = out[next].span;
                out[next] = TokenWithSpan {
                    token: Token::SingleQuotedString(value),
                    span,
                };
                i = next + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Structured binary-literal flags for `ENUM`/`SET` column types, keyed by
/// statement ordinal and type occurrence order (one flag per member).
pub(crate) type EnumSetBinaryOverrides = Vec<(usize, Vec<bool>)>;

/// `ENUM("a", "b")` / `SET(b'101', 0x61)`: MySQL accepts double-quoted string
/// members and bit/hex literals as byte sequences, while sqlparser's type
/// grammar only takes string literals there. Binary members are rewritten to
/// their raw-byte Latin-1 spelling so the lowered type keeps the existing
/// column-charset decoding, while their flags are recorded separately instead
/// of prefixing the literal with a synthetic marker.
fn normalize_enum_set_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, EnumSetBinaryOverrides) {
    let mut overrides = Vec::new();
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    let mut stmt_index = 0usize;
    let mut at_statement_start = true;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            out.push(token.clone());
            at_statement_start = true;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            let current = stmt_index;
            stmt_index += 1;
            let end = statement_end_token(&tokens, i);
            let positions = enum_set_type_positions(&tokens, i, end);
            let mut next_pos = 0usize;
            let mut j = i;
            while j < end {
                if let Some(&(type_idx, open, close)) = positions.get(next_pos)
                    && type_idx == j
                {
                    out.extend_from_slice(&tokens[j..=open]);
                    let (members, flags) = rewrite_enum_set_member_tokens(&tokens[open + 1..close]);
                    out.extend(members);
                    out.push(tokens[close].clone());
                    overrides.push((current, flags));
                    next_pos += 1;
                    j = close + 1;
                    continue;
                }
                out.push(tokens[j].clone());
                j += 1;
            }
            i = end;
            continue;
        }
        out.push(token.clone());
        i += 1;
    }
    (out, overrides)
}

/// `(type_idx, open_paren, close_paren)` of each `ENUM`/`SET` column type in
/// one statement, in token order.
fn enum_set_type_positions(
    tokens: &[TokenWithSpan],
    start: usize,
    end: usize,
) -> Vec<(usize, usize, usize)> {
    if token_is_unquoted_word(&tokens[start].token, "CREATE")
        && let Some(open) = create_table_affinity_open(tokens, start)
        && let Some(close) = matching_token_paren(tokens, open)
    {
        let mut positions = Vec::new();
        let mut item_start = open + 1;
        let mut depth = 0i32;
        let mut j = open + 1;
        while j < close {
            match &tokens[j].token {
                Token::LParen => depth += 1,
                Token::RParen => {
                    if depth > 0 {
                        depth -= 1;
                    }
                }
                Token::Comma if depth == 0 => {
                    if !create_table_item_is_index(tokens, item_start, j)
                        && let Some(position) = first_enum_set_type_in_range(tokens, item_start, j)
                    {
                        positions.push(position);
                    }
                    item_start = j + 1;
                }
                _ => {}
            }
            j += 1;
        }
        if item_start < close
            && !create_table_item_is_index(tokens, item_start, close)
            && let Some(position) = first_enum_set_type_in_range(tokens, item_start, close)
        {
            positions.push(position);
        }
        return positions;
    }
    if token_is_unquoted_word(&tokens[start].token, "ALTER")
        && is_alter_table_statement_tokens(tokens, start)
    {
        let Some(body_start) = alter_table_body_start_token(tokens, start) else {
            return Vec::new();
        };
        let body_start = body_start.min(end);
        let mut positions = Vec::new();
        let mut item_start = body_start;
        let mut depth = 0i32;
        let mut j = body_start;
        while j < end {
            match &tokens[j].token {
                Token::LParen => depth += 1,
                Token::RParen => {
                    if depth > 0 {
                        depth -= 1;
                    }
                }
                Token::Comma if depth == 0 => {
                    if alter_column_spec_may_have_type(tokens, item_start, j)
                        && let Some(position) = first_enum_set_type_in_range(tokens, item_start, j)
                    {
                        positions.push(position);
                    }
                    item_start = j + 1;
                }
                _ => {}
            }
            j += 1;
        }
        if item_start < end
            && alter_column_spec_may_have_type(tokens, item_start, end)
            && let Some(position) = first_enum_set_type_in_range(tokens, item_start, end)
        {
            positions.push(position);
        }
        return positions;
    }
    Vec::new()
}

fn alter_column_spec_may_have_type(tokens: &[TokenWithSpan], start: usize, end: usize) -> bool {
    tokens[start..end]
        .iter()
        .find(|token| !matches!(token.token, Token::Whitespace(_)))
        .is_some_and(|token| {
            ["ADD", "CHANGE", "MODIFY"]
                .iter()
                .any(|word| token_is_unquoted_word(&token.token, word))
        })
}

fn first_enum_set_type_in_range(
    tokens: &[TokenWithSpan],
    start: usize,
    end: usize,
) -> Option<(usize, usize, usize)> {
    let mut depth = 0i32;
    let mut i = start;
    while i < end {
        match &tokens[i].token {
            Token::LParen => depth += 1,
            Token::RParen => {
                if depth > 0 {
                    depth -= 1;
                }
            }
            _ if depth == 0
                && (token_is_unquoted_word(&tokens[i].token, "ENUM")
                    || token_is_unquoted_word(&tokens[i].token, "SET")) =>
            {
                let open = next_non_trivia_token(tokens, i + 1);
                if open < end
                    && matches!(tokens.get(open).map(|t| &t.token), Some(Token::LParen))
                    && let Some(close) = matching_token_paren(tokens, open)
                    && close < end
                {
                    return Some((i, open, close));
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn rewrite_enum_set_member_tokens(tokens: &[TokenWithSpan]) -> (Vec<TokenWithSpan>, Vec<bool>) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut flags = Vec::new();
    let mut i = 0usize;
    let mut segment_has_member = false;
    let mut segment_binary = false;
    let mut depth = 0i32;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::Comma) && depth == 0 {
            if segment_has_member {
                flags.push(segment_binary);
            }
            segment_has_member = false;
            segment_binary = false;
            out.push(token.clone());
            i += 1;
            continue;
        }
        match &token.token {
            Token::LParen => depth += 1,
            Token::RParen => depth = depth.saturating_sub(1),
            _ => {}
        }
        segment_has_member = true;
        let (rewritten, is_binary) = rewrite_enum_set_member_token(tokens, i, token);
        segment_binary |= is_binary;
        out.push(rewritten);
        i += 1;
    }
    if segment_has_member {
        flags.push(segment_binary);
    }
    (out, flags)
}

fn rewrite_enum_set_member_token(
    tokens: &[TokenWithSpan],
    i: usize,
    token: &TokenWithSpan,
) -> (TokenWithSpan, bool) {
    match &token.token {
        Token::DoubleQuotedString(value) => (
            TokenWithSpan {
                token: Token::SingleQuotedString(value.clone()),
                span: token.span,
            },
            false,
        ),
        Token::SingleQuotedByteStringLiteral(bits) | Token::DoubleQuotedByteStringLiteral(bits) => {
            match bit_literal_member(bits) {
                Some(literal) => (
                    TokenWithSpan {
                        token: Token::SingleQuotedString(literal),
                        span: token.span,
                    },
                    true,
                ),
                None => (token.clone(), false),
            }
        }
        Token::HexStringLiteral(hex) => {
            let width = token
                .span
                .end
                .column
                .saturating_sub(token.span.start.column);
            let zero_x_prefixed = width == hex.chars().count() as u64 + 2;
            let attached_ident = zero_x_prefixed
                && tokens.get(i + 1).is_some_and(|next| {
                    token_is_attached(token, next)
                        && matches!(next.token, Token::Word(_) | Token::Number(..))
                });
            match (!attached_ident).then(|| hex_literal_member(hex)).flatten() {
                Some(literal) => (
                    TokenWithSpan {
                        token: Token::SingleQuotedString(literal),
                        span: token.span,
                    },
                    true,
                ),
                None => (token.clone(), false),
            }
        }
        // `0b101` / `0X61` tokenize as a single numeric-prefixed word.
        Token::Word(word) if word.quote_style.is_none() => match zero_prefixed_text(&word.value) {
            Some(literal) => (
                TokenWithSpan {
                    token: Token::SingleQuotedString(literal),
                    span: token.span,
                },
                true,
            ),
            None => (token.clone(), false),
        },
        _ => (token.clone(), false),
    }
}

/// Whether `next` begins exactly where `token` ends (no whitespace between).
fn token_is_attached(token: &TokenWithSpan, next: &TokenWithSpan) -> bool {
    token.span.end.line == next.span.start.line && token.span.end.column == next.span.start.column
}

fn zero_prefixed_text(word: &str) -> Option<String> {
    let bytes = word.as_bytes();
    if bytes.first() != Some(&b'0') {
        return None;
    }
    let rest = word.get(2..)?;
    match bytes.get(1)? {
        b'b' | b'B' if !rest.is_empty() => bit_literal_member(rest),
        b'x' | b'X' if !rest.is_empty() => hex_literal_member(rest),
        _ => None,
    }
}

fn bit_literal_member(bits: &str) -> Option<String> {
    if bits.is_empty() || !bits.bytes().all(|b| b == b'0' || b == b'1') {
        return None;
    }
    bit_member_bytes(bits)
}

fn hex_literal_member(hex: &str) -> Option<String> {
    if hex.is_empty() || !hex.len().is_multiple_of(2) {
        return None;
    }
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    hex_member_bytes(hex)
}

/// `b'10101'` → a quoted literal of the binary bytes.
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
    Some(binary_member_literal(value, byte_len))
}

/// `0x61` / `X'61'` → a quoted literal of the hex digits' bytes.
fn hex_member_bytes(hex: &str) -> Option<String> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let bytes: Vec<u8> = hex
        .as_bytes()
        .chunks(2)
        .map(|pair| {
            let text = std::str::from_utf8(pair).ok()?;
            u8::from_str_radix(text, 16).ok()
        })
        .collect::<Option<_>>()?;
    let mut out = String::with_capacity(bytes.len());
    for byte in bytes {
        out.push(byte as char);
    }
    Some(out)
}

fn binary_member_literal(value: u128, byte_len: usize) -> String {
    let mut out = String::with_capacity(byte_len);
    for index in (0..byte_len).rev() {
        let byte = (value >> (index * 8)) as u8;
        out.push(byte as char);
    }
    out
}

/// MySQL `INSERT INTO t PARTITION (p0, p1) (a, b) VALUES …` — sqlparser only
/// accepts the column list *before* `PARTITION`, so swap the two parenthesized
/// token groups on the token stream (quoted strings and comments are already
/// distinct tokens, so a literal `PARTITION` inside them is never touched).
fn normalize_insert_partition_columns_tokens(tokens: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut at_statement_start = true;
    let mut i = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            out.push(token.clone());
            at_statement_start = true;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            let end = tokens[i..]
                .iter()
                .position(|t| matches!(t.token, Token::SemiColon))
                .map_or(tokens.len(), |rel| i + rel);
            if let Some(rewritten) = rewrite_insert_partition_statement_tokens(&tokens[i..end]) {
                out.extend(rewritten);
                i = end;
                continue;
            }
        }
        out.push(token.clone());
        i += 1;
    }
    out
}

/// Reorder one `INSERT INTO <table> PARTITION (…) (cols) …` statement's token
/// slice into `INSERT INTO <table> (cols) PARTITION (…) …`. Returns `None`
/// when the statement does not have both parenthesized lists in that order.
fn rewrite_insert_partition_statement_tokens(
    tokens: &[TokenWithSpan],
) -> Option<Vec<TokenWithSpan>> {
    let first = tokens.first()?;
    if !token_is_unquoted_word(&first.token, "INSERT") {
        return None;
    }
    // Optional modifiers (`IGNORE`, `LOW_PRIORITY`, `OR …`) may precede `INTO`.
    let mut into_index = 1usize;
    let into = loop {
        let token = tokens.get(into_index)?;
        if matches!(token.token, Token::Whitespace(_)) {
            into_index += 1;
            continue;
        }
        if token_is_unquoted_word(&token.token, "INTO") {
            break into_index;
        }
        if matches!(token.token, Token::Word(_)) {
            into_index += 1;
            continue;
        }
        return None;
    };
    let table_start = next_non_trivia_token(tokens, into + 1);
    let table_end = qualified_ident_tokens_end(tokens, table_start)?;
    let partition = next_non_trivia_token(tokens, table_end);
    if !tokens
        .get(partition)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "PARTITION"))
    {
        return None;
    }
    let part_open = next_non_trivia_token(tokens, partition + 1);
    if !matches!(tokens.get(part_open).map(|t| &t.token), Some(Token::LParen)) {
        return None;
    }
    let part_close = matching_token_paren(tokens, part_open)?;
    let col_open = next_non_trivia_token(tokens, part_close + 1);
    if !matches!(tokens.get(col_open).map(|t| &t.token), Some(Token::LParen)) {
        return None;
    }
    let col_close = matching_token_paren(tokens, col_open)?;
    let span = tokens[partition].span;
    let mut out = Vec::with_capacity(tokens.len());
    out.extend_from_slice(&tokens[..table_end]);
    out.push(space_token(span));
    out.extend_from_slice(&tokens[col_open..=col_close]);
    out.push(space_token(span));
    out.extend_from_slice(&tokens[partition..=part_close]);
    out.extend_from_slice(&tokens[col_close + 1..]);
    Some(out)
}

/// TiDB `CREATE DATABASE db PLACEMENT POLICY p`: sqlparser has no grammar for
/// the option, so drop the `PLACEMENT POLICY …` suffix token run (the policy
/// itself has no observable effect here). Only statement-start unquoted
/// `CREATE DATABASE` is considered, so strings and comments are untouched.
fn normalize_create_database_placement_tokens(tokens: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut at_statement_start = true;
    let mut i = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            out.push(token.clone());
            at_statement_start = true;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            let end = tokens[i..]
                .iter()
                .position(|t| matches!(t.token, Token::SemiColon))
                .map_or(tokens.len(), |rel| i + rel);
            out.extend(rewrite_create_database_placement_tokens(&tokens[i..end]));
            i = end;
            continue;
        }
        out.push(token.clone());
        i += 1;
    }
    out
}

/// Truncate one `CREATE DATABASE …` token slice at a top-level `PLACEMENT
/// POLICY` clause, trimming the whitespace before it (matches the previous
/// text `trim_end` behavior).
fn rewrite_create_database_placement_tokens(tokens: &[TokenWithSpan]) -> Vec<TokenWithSpan> {
    let Some(first) = tokens.first() else {
        return Vec::new();
    };
    if !token_is_unquoted_word(&first.token, "CREATE") {
        return tokens.to_vec();
    }
    let database = next_non_trivia_token(tokens, 1);
    if !tokens
        .get(database)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "DATABASE"))
    {
        return tokens.to_vec();
    }
    let mut depth = 0i32;
    let mut i = database + 1;
    while i < tokens.len() {
        match &tokens[i].token {
            Token::LParen => depth += 1,
            Token::RParen => depth -= 1,
            Token::Word(word)
                if word.quote_style.is_none()
                    && depth == 0
                    && word.value.eq_ignore_ascii_case("PLACEMENT") =>
            {
                let policy = next_non_trivia_token(tokens, i + 1);
                if tokens
                    .get(policy)
                    .is_some_and(|t| token_is_unquoted_word(&t.token, "POLICY"))
                {
                    let mut cut = i;
                    while cut > 0 && matches!(tokens[cut - 1].token, Token::Whitespace(_)) {
                        cut -= 1;
                    }
                    return tokens[..cut].to_vec();
                }
            }
            _ => {}
        }
        i += 1;
    }
    tokens.to_vec()
}

/// Private separator joining the parts of a `[db.]table.column` name written in
/// a `CREATE TABLE` column definition or `ALTER TABLE … MODIFY/CHANGE COLUMN`.
/// DDL splits on it to reproduce TiDB's `checkContainDotColumn` errors
/// (1102 / 1103) using the resolved target schema and table.
pub const QUALIFIED_COLUMN_SEP: char = '\u{1}';

/// TiDB accepts `db.table.column` / `table.column` as a column name in
/// `CREATE TABLE` and `ALTER TABLE … MODIFY/CHANGE`; sqlparser's grammar takes
/// a single identifier there, so join the dotted parts into one backtick-quoted
/// identifier and let DDL validate the namespace. Strings and comments are
/// already distinct tokens, so they can never be mistaken for identifiers.
fn normalize_qualified_column_names_tokens(tokens: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        if token_is_unquoted_word(&tokens[i].token, "CREATE")
            && let Some(open) = create_table_column_list_open(&tokens, i)
        {
            let after = collect_create_table_column_edits(&tokens, open, &mut edits);
            i = after;
            continue;
        }
        if token_is_unquoted_word(&tokens[i].token, "ALTER")
            && let Some(end) = alter_table_statement_end(&tokens, i)
        {
            collect_alter_table_column_edits(&tokens, i, end, &mut edits);
            i = end;
            continue;
        }
        i += 1;
    }
    if edits.is_empty() {
        return tokens;
    }
    let mut out = Vec::with_capacity(tokens.len());
    let mut edits = edits.into_iter().peekable();
    let mut i = 0usize;
    while i < tokens.len() {
        if let Some(&(start, end, ref joined)) = edits.peek()
            && start == i
        {
            let span = tokens[start].span;
            out.push(TokenWithSpan {
                token: Token::make_word(joined, Some('`')),
                span,
            });
            i = end;
            edits.next();
            continue;
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    out
}

/// Token value of an identifier part (plain or quoted) usable in a dotted
/// column-name chain.
fn identifier_token_value(token: &Token) -> Option<String> {
    match token {
        Token::Word(word) => Some(word.value.clone()),
        Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => Some(value.clone()),
        Token::Number(value, _)
            if !value.is_empty()
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_') =>
        {
            Some(value.clone())
        }
        _ => None,
    }
}

/// Read a dotted identifier chain starting at `start`. Returns the index right
/// after the chain and the joined name when the chain has two or more parts
/// (separated by [`QUALIFIED_COLUMN_SEP`]). A single-part chain returns
/// `(end, None)`; a dangling dot or non-identifier after a dot returns `None`
/// so the caller leaves the original tokens untouched.
fn qualified_column_chain(
    tokens: &[TokenWithSpan],
    start: usize,
) -> Option<(usize, Option<String>)> {
    let mut parts = vec![identifier_token_value(&tokens.get(start)?.token)?];
    let mut end = start + 1;
    loop {
        let dot = next_non_trivia_token(tokens, end);
        if !matches!(tokens.get(dot).map(|t| &t.token), Some(Token::Period)) {
            break;
        }
        let next = next_non_trivia_token(tokens, dot + 1);
        let value = tokens
            .get(next)
            .and_then(|token| identifier_token_value(&token.token))?;
        parts.push(value);
        end = next + 1;
    }
    let joined = (parts.len() >= 2).then(|| parts.join(&QUALIFIED_COLUMN_SEP.to_string()));
    Some((end, joined))
}

/// Index of the `(` opening a `CREATE TABLE` column list at `create`, or
/// `None` when the statement is not `CREATE [OR REPLACE] [TEMPORARY] TABLE
/// [IF [NOT] EXISTS] <name> (…)`.
fn create_table_column_list_open(tokens: &[TokenWithSpan], create: usize) -> Option<usize> {
    let mut i = next_non_trivia_token(tokens, create + 1);
    if tokens
        .get(i)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "OR"))
    {
        i = next_non_trivia_token(tokens, i + 1);
        if !tokens
            .get(i)
            .is_some_and(|t| token_is_unquoted_word(&t.token, "REPLACE"))
        {
            return None;
        }
        i = next_non_trivia_token(tokens, i + 1);
    }
    if tokens
        .get(i)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "TEMPORARY"))
    {
        i = next_non_trivia_token(tokens, i + 1);
    }
    if !tokens
        .get(i)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "TABLE"))
    {
        return None;
    }
    i = next_non_trivia_token(tokens, i + 1);
    if tokens
        .get(i)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "IF"))
    {
        i = next_non_trivia_token(tokens, i + 1);
        if tokens
            .get(i)
            .is_some_and(|t| token_is_unquoted_word(&t.token, "NOT"))
        {
            i = next_non_trivia_token(tokens, i + 1);
        }
        if !tokens
            .get(i)
            .is_some_and(|t| token_is_unquoted_word(&t.token, "EXISTS"))
        {
            return None;
        }
        i = next_non_trivia_token(tokens, i + 1);
    }
    let after_name = qualified_ident_tokens_end(tokens, i)?;
    let open = next_non_trivia_token(tokens, after_name);
    matches!(tokens.get(open).map(|t| &t.token), Some(Token::LParen)).then_some(open)
}

fn is_column_list_constraint_token(token: &Token) -> bool {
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
    .any(|kw| token_is_unquoted_word(token, kw))
}

/// Collect qualified column-name edits inside a `CREATE TABLE` column list.
/// Returns the index right after the matching `)` (or the end of the token
/// stream for an unterminated list).
fn collect_create_table_column_edits(
    tokens: &[TokenWithSpan],
    open: usize,
    edits: &mut Vec<(usize, usize, String)>,
) -> usize {
    let mut i = open + 1;
    let mut depth = 1i32;
    let mut at_def_start = true;
    while i < tokens.len() {
        match &tokens[i].token {
            Token::Whitespace(_) => {
                i += 1;
                continue;
            }
            Token::LParen => {
                depth += 1;
                at_def_start = false;
                i += 1;
                continue;
            }
            Token::RParen => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return i;
                }
                at_def_start = false;
                continue;
            }
            Token::Comma if depth == 1 => {
                at_def_start = true;
                i += 1;
                continue;
            }
            _ => {}
        }
        if depth == 1 && at_def_start {
            at_def_start = false;
            if !is_column_list_constraint_token(&tokens[i].token)
                && let Some((end, joined)) = qualified_column_chain(tokens, i)
            {
                if let Some(joined) = joined {
                    edits.push((i, end, joined));
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    tokens.len()
}

/// End index (after the `;`, or the end of the stream) of an `ALTER TABLE`
/// statement starting at `alter`, or `None` when it is not `ALTER TABLE
/// <name>`.
fn alter_table_statement_end(tokens: &[TokenWithSpan], alter: usize) -> Option<usize> {
    let table = next_non_trivia_token(tokens, alter + 1);
    if !tokens
        .get(table)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "TABLE"))
    {
        return None;
    }
    let name = next_non_trivia_token(tokens, table + 1);
    let mut i = qualified_ident_tokens_end(tokens, name)?;
    let mut depth = 0i32;
    while i < tokens.len() {
        match &tokens[i].token {
            Token::LParen => depth += 1,
            Token::RParen => depth -= 1,
            Token::SemiColon if depth == 0 => return Some(i + 1),
            _ => {}
        }
        i += 1;
    }
    Some(tokens.len())
}

/// Collect qualified column-name edits after `MODIFY [COLUMN]` and `CHANGE
/// [COLUMN] old new` at top level of an `ALTER TABLE` statement.
fn collect_alter_table_column_edits(
    tokens: &[TokenWithSpan],
    alter: usize,
    end: usize,
    edits: &mut Vec<(usize, usize, String)>,
) {
    let table = next_non_trivia_token(tokens, alter + 1);
    let name = next_non_trivia_token(tokens, table + 1);
    let Some(mut i) = qualified_ident_tokens_end(tokens, name) else {
        return;
    };
    let mut depth = 0i32;
    while i < end {
        match &tokens[i].token {
            Token::LParen => {
                depth += 1;
                i += 1;
                continue;
            }
            Token::RParen => {
                depth -= 1;
                i += 1;
                continue;
            }
            _ => {}
        }
        if depth == 0 && token_is_unquoted_word(&tokens[i].token, "MODIFY") {
            let mut j = next_non_trivia_token(tokens, i + 1);
            if tokens
                .get(j)
                .is_some_and(|t| token_is_unquoted_word(&t.token, "COLUMN"))
            {
                j = next_non_trivia_token(tokens, j + 1);
            }
            if let Some((chain_end, joined)) = qualified_column_chain(tokens, j) {
                if let Some(joined) = joined {
                    edits.push((j, chain_end, joined));
                }
                i = chain_end;
                continue;
            }
        } else if depth == 0 && token_is_unquoted_word(&tokens[i].token, "CHANGE") {
            let mut j = next_non_trivia_token(tokens, i + 1);
            if tokens
                .get(j)
                .is_some_and(|t| token_is_unquoted_word(&t.token, "COLUMN"))
            {
                j = next_non_trivia_token(tokens, j + 1);
            }
            if let Some((chain_end, joined)) = qualified_column_chain(tokens, j) {
                if let Some(joined) = joined {
                    edits.push((j, chain_end, joined));
                }
                let next = next_non_trivia_token(tokens, chain_end);
                if let Some((next_end, next_joined)) = qualified_column_chain(tokens, next) {
                    if let Some(joined) = next_joined {
                        edits.push((next, next_end, joined));
                    }
                    i = next_end;
                } else {
                    i = next;
                }
                continue;
            }
        }
        i += 1;
    }
}

/// TiDB allows expressions in a `FOREIGN KEY` column list (`FOREIGN KEY fk
/// ((cast(doc->'$[*]' as signed array)))`). sqlparser's grammar only accepts
/// identifiers there; replace each non-identifier item with the hidden column
/// name TiDB generates (`_V$_<constraint>_<pos>`) so DDL reports the same
/// missing-column error. Strings and comments are distinct tokens here, so a
/// literal `FOREIGN KEY` is never rewritten.
fn normalize_foreign_key_expression_columns_tokens(
    tokens: Vec<TokenWithSpan>,
) -> Vec<TokenWithSpan> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    while i < tokens.len() {
        if token_is_unquoted_word(&tokens[i].token, "FOREIGN") {
            let key = next_non_trivia_token(&tokens, i + 1);
            if key < tokens.len() && token_is_unquoted_word(&tokens[key].token, "KEY") {
                let mut open = next_non_trivia_token(&tokens, key + 1);
                let mut fk_name = None;
                if open < tokens.len()
                    && !matches!(tokens[open].token, Token::LParen)
                    && let Some(name) = foreign_key_name_token(&tokens[open].token)
                {
                    fk_name = Some(name);
                    open = next_non_trivia_token(&tokens, open + 1);
                }
                if open < tokens.len()
                    && matches!(tokens[open].token, Token::LParen)
                    && let Some(close) = matching_token_paren(&tokens, open)
                {
                    let name = fk_name.unwrap_or_else(|| format!("fk_{i}"));
                    if let Some(inner) = rewrite_foreign_key_inner_tokens(
                        &tokens[open + 1..close],
                        &name,
                        tokens[open].span,
                    ) {
                        out.extend_from_slice(&tokens[i..=open]);
                        out.extend(inner);
                        out.push(tokens[close].clone());
                        i = close + 1;
                        continue;
                    }
                }
            }
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    out
}

/// Constraint name on a `FOREIGN KEY <name> (…)` clause (unquoted, backtick or
/// double-quoted). A single-quoted name keeps its quotes, matching the previous
/// text scan (`trim_matches('`')` / `trim_matches('"')` only).
fn foreign_key_name_token(token: &Token) -> Option<String> {
    match token {
        Token::Word(word) => Some(word.value.clone()),
        Token::DoubleQuotedString(value) => Some(value.clone()),
        Token::SingleQuotedString(value) => Some(format!("'{value}'")),
        _ => None,
    }
}

/// True when a `FOREIGN KEY` key part is a plain identifier (one word, number
/// or quoted identifier whose value is all ASCII alphanumerics, `_` or `$`
/// with no whitespace or expression syntax). Anything else is replaced by the
/// hidden `_V$_<name>_<pos>` column.
fn foreign_key_item_is_identifier(item: &[TokenWithSpan]) -> bool {
    let mut code = item
        .iter()
        .filter(|token| !matches!(token.token, Token::Whitespace(_)));
    let Some(token) = code.next() else {
        return false;
    };
    if code.next().is_some() {
        return false;
    }
    let value = match &token.token {
        Token::Word(word) => word.value.as_str(),
        Token::Number(value, _) => value.as_str(),
        Token::SingleQuotedString(_) | Token::DoubleQuotedString(_) => return false,
        _ => return false,
    };
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'))
}

/// Rebuild the token slice inside a `FOREIGN KEY (…)` list when at least one
/// key part is an expression. Returns `None` when every part is already an
/// identifier (leaving the original tokens and their spacing untouched).
fn rewrite_foreign_key_inner_tokens(
    inner: &[TokenWithSpan],
    fk_name: &str,
    open_span: sqlparser::tokenizer::Span,
) -> Option<Vec<TokenWithSpan>> {
    let mut items: Vec<(usize, usize)> = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;
    for (idx, token) in inner.iter().enumerate() {
        match token.token {
            Token::LParen => depth += 1,
            Token::RParen => depth -= 1,
            Token::Comma if depth == 0 => {
                items.push((start, idx));
                start = idx + 1;
            }
            _ => {}
        }
    }
    items.push((start, inner.len()));
    let changed = items
        .iter()
        .any(|&(begin, end)| !foreign_key_item_is_identifier(&inner[begin..end]));
    if !changed {
        return None;
    }
    let mut out = Vec::new();
    for (part_idx, &(begin, end)) in items.iter().enumerate() {
        if part_idx > 0 {
            out.push(TokenWithSpan {
                token: Token::Comma,
                span: open_span,
            });
            out.push(space_token(open_span));
        }
        if foreign_key_item_is_identifier(&inner[begin..end]) {
            let first = inner[begin..end]
                .iter()
                .position(|token| !matches!(token.token, Token::Whitespace(_)))
                .map(|rel| begin + rel)
                .unwrap_or(begin);
            let last = inner[begin..end]
                .iter()
                .rposition(|token| !matches!(token.token, Token::Whitespace(_)))
                .map(|rel| begin + rel)
                .unwrap_or(first);
            out.extend_from_slice(&inner[first..=last]);
        } else {
            let span = inner[begin..end]
                .first()
                .map(|token| token.span)
                .unwrap_or(open_span);
            out.push(TokenWithSpan {
                token: Token::make_word(&format!("_V$_{fk_name}_{part_idx}"), None),
                span,
            });
        }
    }
    Some(out)
}

/// Byte offset in `sql` for a tokenizer `Location` (1-based line and column
/// counted in characters, matching sqlparser's tokenizer).
fn location_byte_offset(sql: &str, location: Location) -> Option<usize> {
    if location.line == 0 || location.column == 0 {
        return None;
    }
    let mut line = 1u64;
    let mut line_start = 0usize;
    if line != location.line {
        for (idx, ch) in sql.char_indices() {
            if ch == '\n' {
                line += 1;
                line_start = idx + 1;
                if line == location.line {
                    break;
                }
            }
        }
    }
    if line != location.line {
        return None;
    }
    let mut column = 1u64;
    let mut offset = line_start;
    while column < location.column {
        let ch = sql[offset..].chars().next()?;
        if ch == '\n' {
            return None;
        }
        offset += ch.len_utf8();
        column += 1;
    }
    Some(offset)
}

/// Original source text spanning the tokens in `start..end` (excluding
/// surrounding whitespace).
fn token_range_source_text(
    sql: &str,
    tokens: &[TokenWithSpan],
    start: usize,
    end: usize,
) -> Option<String> {
    let last = prev_non_trivia_token(tokens, end)?;
    if last < start {
        return None;
    }
    let start_offset = location_byte_offset(sql, tokens.get(start)?.span.start)?;
    let end_offset = location_byte_offset(sql, tokens.get(last)?.span.end)?;
    if start_offset >= end_offset {
        return None;
    }
    let text = sql.get(start_offset..end_offset)?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// TiDB stale-read clauses sqlparser's grammar lacks:
/// - `FROM t AS OF TIMESTAMP <expr>` becomes sqlparser's table version
///   `FROM t TIMESTAMP AS OF <expr>`; the count of rewritten clauses is
///   returned so lowering can accept exactly that many `TableVersion` nodes.
/// - `SET [SESSION|GLOBAL] TRANSACTION … AS OF TIMESTAMP <expr>` drops the
///   clause (the session detects stale-read intent from the raw statement).
/// - `START TRANSACTION|BEGIN … AS OF TIMESTAMP <expr>` drops the clause and
///   records the raw operand text for lowering into `BeginStmt::as_of_ts`.
fn normalize_as_of_timestamp_tokens(
    sql: &str,
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, usize, Vec<Option<String>>) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut count = 0usize;
    let mut begin_as_of: Vec<Option<String>> = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut set_transaction = false;
    let mut begin_transaction = false;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            out.push(token.clone());
            at_statement_start = true;
            set_transaction = false;
            begin_transaction = false;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            if token_is_unquoted_word(&token.token, "SET") {
                let mut j = next_non_trivia_token(&tokens, i + 1);
                if tokens.get(j).is_some_and(|t| {
                    token_is_unquoted_word(&t.token, "SESSION")
                        || token_is_unquoted_word(&t.token, "GLOBAL")
                }) {
                    j = next_non_trivia_token(&tokens, j + 1);
                }
                if tokens
                    .get(j)
                    .is_some_and(|t| token_is_unquoted_word(&t.token, "TRANSACTION"))
                {
                    set_transaction = true;
                }
            }
            begin_transaction = token_is_unquoted_word(&token.token, "BEGIN")
                || (token_is_unquoted_word(&token.token, "START") && {
                    let next = next_non_trivia_token(&tokens, i + 1);
                    tokens.get(next).is_some_and(|t| {
                        token_is_unquoted_word(&t.token, "TRANSACTION")
                            || token_is_unquoted_word(&t.token, "TRAN")
                    })
                });
            if begin_transaction {
                begin_as_of.push(None);
            }
        }
        if token_is_unquoted_word(&token.token, "AS") {
            let of = next_non_trivia_token(&tokens, i + 1);
            let ts = next_non_trivia_token(&tokens, of + 1);
            if tokens
                .get(of)
                .is_some_and(|t| token_is_unquoted_word(&t.token, "OF"))
                && tokens
                    .get(ts)
                    .is_some_and(|t| token_is_unquoted_word(&t.token, "TIMESTAMP"))
            {
                if set_transaction || begin_transaction {
                    if let Some(end) = as_of_expr_end_tokens(&tokens, ts + 1) {
                        if begin_transaction {
                            let start = next_non_trivia_token(&tokens, ts + 1);
                            if let Some(raw) = token_range_source_text(sql, &tokens, start, end)
                                && let Some(slot) = begin_as_of.last_mut()
                            {
                                *slot = Some(raw);
                            }
                        }
                        i = end;
                        continue;
                    }
                } else {
                    let span = tokens[i].span;
                    out.push(replacement_word("TIMESTAMP", &tokens[i]));
                    out.push(space_token(span));
                    out.push(replacement_word("AS", &tokens[i]));
                    out.push(space_token(span));
                    out.push(replacement_word("OF", &tokens[ts]));
                    count += 1;
                    i = ts + 1;
                    continue;
                }
            }
        }
        out.push(token.clone());
        i += 1;
    }
    (out, count, begin_as_of)
}

/// End token index of the `AS OF TIMESTAMP` operand starting at `start`:
/// a primary (`literal`, function call, parenthesized expression, variable,
/// dotted name) and any `±` arithmetic chain with `INTERVAL <n> <unit>`.
/// Returns `None` when no operand token is present.
fn as_of_expr_end_tokens(tokens: &[TokenWithSpan], start: usize) -> Option<usize> {
    let mut end = as_of_primary_end_tokens(tokens, start)?;
    loop {
        let op = next_non_trivia_token(tokens, end);
        let Some(token) = tokens.get(op) else {
            break;
        };
        if !matches!(token.token, Token::Plus | Token::Minus) {
            break;
        }
        let rhs = next_non_trivia_token(tokens, op + 1);
        let next_end = if tokens
            .get(rhs)
            .is_some_and(|t| token_is_unquoted_word(&t.token, "INTERVAL"))
        {
            let Some(prim) = as_of_primary_end_tokens(tokens, rhs + 1) else {
                break;
            };
            let unit = next_non_trivia_token(tokens, prim);
            if tokens
                .get(unit)
                .is_some_and(|t| matches!(t.token, Token::Word(_)))
            {
                unit + 1
            } else {
                prim
            }
        } else {
            let Some(prim) = as_of_primary_end_tokens(tokens, rhs) else {
                break;
            };
            prim
        };
        end = next_end;
    }
    Some(end)
}

/// One primary operand of an `AS OF TIMESTAMP` expression. Consumes optional
/// unary signs, then a parenthesized expression, literal, variable/dotted name
/// and an optional trailing call parenthesis list.
fn as_of_primary_end_tokens(tokens: &[TokenWithSpan], start: usize) -> Option<usize> {
    let mut i = next_non_trivia_token(tokens, start);
    match tokens.get(i)?.token {
        Token::Plus | Token::Minus => {
            i = next_non_trivia_token(tokens, i + 1);
        }
        _ => {}
    }
    let token = tokens.get(i)?;
    match &token.token {
        Token::LParen => return matching_token_paren(tokens, i).map(|close| close + 1),
        Token::SingleQuotedString(_)
        | Token::DoubleQuotedString(_)
        | Token::HexStringLiteral(_)
        | Token::NationalStringLiteral(_)
        | Token::SingleQuotedByteStringLiteral(_)
        | Token::DoubleQuotedByteStringLiteral(_)
        | Token::Placeholder(_) => return Some(i + 1),
        Token::Word(_) | Token::Number(_, _) => {}
        _ => return None,
    }
    let mut end = i + 1;
    loop {
        let dot = next_non_trivia_token(tokens, end);
        if !matches!(tokens.get(dot).map(|t| &t.token), Some(Token::Period)) {
            break;
        }
        let part = next_non_trivia_token(tokens, dot + 1);
        if !matches!(
            tokens.get(part).map(|t| &t.token),
            Some(Token::Word(_) | Token::Number(_, _))
        ) {
            break;
        }
        end = part + 1;
    }
    let call = next_non_trivia_token(tokens, end);
    if matches!(tokens.get(call).map(|t| &t.token), Some(Token::LParen))
        && let Some(close) = matching_token_paren(tokens, call)
    {
        end = close + 1;
    }
    Some(end)
}

/// Structured exception produced by a TiDB hypothetical DDL rewrite.
enum HypoStatementRewrite {
    None,
    Alter(AlterSpecOverride),
    CreateIndex,
}

/// TiDB `TYPE HYPO` index DDL and `SET HYPO TIFLASH REPLICA` are not in
/// sqlparser's grammar:
/// `CREATE INDEX … TYPE HYPO` drops the `TYPE HYPO` tokens and records the
/// statement ordinal in `create_index_hypo`; `DROP HYPO INDEX` drops the `HYPO`
/// keyword; and `ALTER TABLE … SET HYPO TIFLASH REPLICA n` is replaced with a
/// placeholder and returned as [`AlterSpecOverride::HypoTiFlashReplica`].
fn normalize_hypo_ddl_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, AlterSpecOverrides, Vec<usize>) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut overrides = Vec::new();
    let mut create_index_hypo = Vec::new();
    let mut at_statement_start = true;
    let mut stmt_index = 0usize;
    let mut i = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            out.push(token.clone());
            at_statement_start = true;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            let current_index = stmt_index;
            stmt_index += 1;
            let end = tokens[i..]
                .iter()
                .position(|t| matches!(t.token, Token::SemiColon))
                .map_or(tokens.len(), |rel| i + rel);
            if let Some((rewritten, extra)) = rewrite_hypo_statement_tokens(&tokens[i..end]) {
                out.extend(rewritten);
                match extra {
                    HypoStatementRewrite::None => {}
                    HypoStatementRewrite::Alter(ov) => {
                        overrides.push((current_index, 0, ov));
                    }
                    HypoStatementRewrite::CreateIndex => create_index_hypo.push(current_index),
                }
                i = end;
                continue;
            }
        }
        out.push(token.clone());
        i += 1;
    }
    (out, overrides, create_index_hypo)
}

fn rewrite_hypo_statement_tokens(
    tokens: &[TokenWithSpan],
) -> Option<(Vec<TokenWithSpan>, HypoStatementRewrite)> {
    let first = tokens.first()?;
    if token_is_unquoted_word(&first.token, "ALTER") {
        return rewrite_hypo_alter_tokens(tokens).map(|(tokens, count)| {
            (
                tokens,
                HypoStatementRewrite::Alter(AlterSpecOverride::HypoTiFlashReplica(count)),
            )
        });
    }
    if token_is_unquoted_word(&first.token, "DROP") {
        let hypo = next_non_trivia_token(tokens, 1);
        if !tokens
            .get(hypo)
            .is_some_and(|t| token_is_unquoted_word(&t.token, "HYPO"))
        {
            return None;
        }
        let index = next_non_trivia_token(tokens, hypo + 1);
        if !tokens
            .get(index)
            .is_some_and(|t| token_is_unquoted_word(&t.token, "INDEX"))
        {
            return None;
        }
        return Some((
            tokens
                .iter()
                .enumerate()
                .filter(|(idx, _)| *idx != hypo)
                .map(|(_, token)| token.clone())
                .collect(),
            HypoStatementRewrite::None,
        ));
    }
    if token_is_unquoted_word(&first.token, "CREATE") {
        return rewrite_hypo_create_index_tokens(tokens)
            .map(|tokens| (tokens, HypoStatementRewrite::CreateIndex));
    }
    None
}

fn rewrite_hypo_alter_tokens(tokens: &[TokenWithSpan]) -> Option<(Vec<TokenWithSpan>, u8)> {
    let table_kw = next_non_trivia_token(tokens, 1);
    if !tokens
        .get(table_kw)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "TABLE"))
    {
        return None;
    }
    let name_start = next_non_trivia_token(tokens, table_kw + 1);
    let after_table = qualified_ident_tokens_end(tokens, name_start)?;
    let set = next_non_trivia_token(tokens, after_table);
    if !tokens
        .get(set)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "SET"))
    {
        return None;
    }
    let hypo = next_non_trivia_token(tokens, set + 1);
    let tiflash = next_non_trivia_token(tokens, hypo + 1);
    let replica = next_non_trivia_token(tokens, tiflash + 1);
    let number = next_non_trivia_token(tokens, replica + 1);
    for (idx, kw) in [(hypo, "HYPO"), (tiflash, "TIFLASH"), (replica, "REPLICA")] {
        if !tokens
            .get(idx)
            .is_some_and(|t| token_is_unquoted_word(&t.token, kw))
        {
            return None;
        }
    }
    let number_token = tokens.get(number)?;
    let Token::Number(count_text, _) = &number_token.token else {
        return None;
    };
    if count_text.is_empty() || !count_text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let count = count_text.parse::<u8>().ok()?;
    if tokens[number + 1..]
        .iter()
        .any(|t| !matches!(t.token, Token::Whitespace(_)))
    {
        return None;
    }
    let span = tokens[set].span;
    let mut out: Vec<TokenWithSpan> = tokens[..after_table].to_vec();
    out.push(space_token(span));
    push_alter_spec_placeholder(&mut out, span);
    Some((out, count))
}

fn rewrite_hypo_create_index_tokens(tokens: &[TokenWithSpan]) -> Option<Vec<TokenWithSpan>> {
    let mut index_kw = next_non_trivia_token(tokens, 1);
    let starts_index = tokens
        .get(index_kw)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "INDEX"));
    if !starts_index {
        let modifier = tokens.get(index_kw).is_some_and(|t| {
            ["UNIQUE", "FULLTEXT", "SPATIAL"]
                .iter()
                .any(|kw| token_is_unquoted_word(&t.token, kw))
        });
        if !modifier {
            return None;
        }
        index_kw = next_non_trivia_token(tokens, index_kw + 1);
        if !tokens
            .get(index_kw)
            .is_some_and(|t| token_is_unquoted_word(&t.token, "INDEX"))
        {
            return None;
        }
    }
    let mut depth = 0i32;
    let mut found = None;
    let mut j = index_kw + 1;
    while j < tokens.len() {
        match &tokens[j].token {
            Token::LParen => depth += 1,
            Token::RParen => depth -= 1,
            _ if depth == 0 && token_is_unquoted_word(&tokens[j].token, "TYPE") => {
                let hypo = next_non_trivia_token(tokens, j + 1);
                if tokens
                    .get(hypo)
                    .is_some_and(|t| token_is_unquoted_word(&t.token, "HYPO"))
                {
                    found = Some((j, hypo));
                    break;
                }
            }
            _ => {}
        }
        j += 1;
    }
    let (type_pos, hypo_pos) = found?;
    Some(
        tokens
            .iter()
            .enumerate()
            .filter(|(idx, _)| *idx != type_pos && *idx != hypo_pos)
            .map(|(_, token)| token.clone())
            .collect(),
    )
}

/// Structured index options recovered from TiDB/MySQL syntax sqlparser cannot
/// represent, keyed by `(statement ordinal, index definition ordinal)`.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct IndexOptionsOverride {
    pub global: bool,
    pub invisible: bool,
    pub clustered: bool,
    pub nonclustered: bool,
}

pub(crate) type IndexOptionsOverrides = Vec<(usize, usize, IndexOptionsOverride)>;

/// Structured flags for an inline column-level `PRIMARY KEY` definition,
/// keyed by statement ordinal.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct InlinePrimaryKeyOverride {
    pub global: bool,
    pub clustered: bool,
    pub nonclustered: bool,
}

pub(crate) type InlinePrimaryKeyOverrides = Vec<(usize, InlinePrimaryKeyOverride)>;

fn merge_index_option_override(
    overrides: &mut IndexOptionsOverrides,
    stmt_index: usize,
    index_index: usize,
    change: impl FnOnce(&mut IndexOptionsOverride),
) {
    if let Some((_, _, existing)) = overrides
        .iter_mut()
        .find(|(stmt, index, _)| *stmt == stmt_index && *index == index_index)
    {
        change(existing);
    } else {
        let mut ov = IndexOptionsOverride::default();
        change(&mut ov);
        overrides.push((stmt_index, index_index, ov));
    }
}

fn merge_inline_primary_key_override(
    overrides: &mut InlinePrimaryKeyOverrides,
    stmt_index: usize,
    change: impl FnOnce(&mut InlinePrimaryKeyOverride),
) {
    if let Some((_, existing)) = overrides.iter_mut().find(|(stmt, _)| *stmt == stmt_index) {
        change(existing);
    } else {
        let mut ov = InlinePrimaryKeyOverride::default();
        change(&mut ov);
        overrides.push((stmt_index, ov));
    }
}

fn merge_index_option_overrides(overrides: IndexOptionsOverrides) -> IndexOptionsOverrides {
    let mut merged = IndexOptionsOverrides::new();
    for (stmt_index, index_index, ov) in overrides {
        merge_index_option_override(&mut merged, stmt_index, index_index, |target| {
            target.global |= ov.global;
            target.invisible |= ov.invisible;
            target.clustered |= ov.clustered;
            target.nonclustered |= ov.nonclustered;
        });
    }
    merged
}

fn merge_inline_primary_key_overrides(
    overrides: InlinePrimaryKeyOverrides,
) -> InlinePrimaryKeyOverrides {
    let mut merged = InlinePrimaryKeyOverrides::new();
    for (stmt_index, ov) in overrides {
        merge_inline_primary_key_override(&mut merged, stmt_index, |target| {
            target.global |= ov.global;
            target.clustered |= ov.clustered;
            target.nonclustered |= ov.nonclustered;
        });
    }
    merged
}

fn index_range_ordinal(ranges: &[(usize, usize)], pos: usize) -> Option<usize> {
    ranges
        .iter()
        .position(|&(start, end)| start <= pos && pos < end)
}

/// MySQL index visibility (`VISIBLE`/`INVISIBLE`) is not modeled by
/// sqlparser's index options: drop the keyword tokens and record the
/// `(statement, index definition)` ordinal of every `INVISIBLE` index for
/// lowering (`VISIBLE` is the default). `ALTER TABLE … ALTER INDEX idx
/// [IN]VISIBLE` is already consumed by [`normalize_alter_spec_tokens`] before
/// this pass runs.
fn normalize_index_visibility_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, IndexOptionsOverrides) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut overrides = Vec::new();
    let mut at_statement_start = true;
    let mut stmt_index = 0usize;
    let mut i = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            out.push(token.clone());
            at_statement_start = true;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            let current_index = stmt_index;
            stmt_index += 1;
            let end = statement_end_token(&tokens, i);
            let ranges = visibility_index_ranges(&tokens, i, end);
            let mut j = i;
            while j < end {
                let token = &tokens[j];
                if token_is_unquoted_word(&token.token, "INVISIBLE") {
                    if let Some(ordinal) = index_range_ordinal(&ranges, j) {
                        merge_index_option_override(&mut overrides, current_index, ordinal, |ov| {
                            ov.invisible = true
                        });
                    }
                    out.push(space_token(token.span));
                    j += 1;
                    continue;
                }
                if token_is_unquoted_word(&token.token, "VISIBLE") {
                    out.push(space_token(token.span));
                    j += 1;
                    continue;
                }
                out.push(token.clone());
                j += 1;
            }
            i = end;
            continue;
        }
        out.push(token.clone());
        i += 1;
    }
    (out, overrides)
}

fn next_non_trivia_token_before(
    tokens: &[TokenWithSpan],
    mut index: usize,
    end: usize,
) -> Option<usize> {
    while index < end {
        if !matches!(tokens[index].token, Token::Whitespace(_)) {
            return Some(index);
        }
        index += 1;
    }
    None
}

/// Token ranges of the index-defining items in a statement, in source order;
/// the range position is the index definition ordinal consumed while lowering.
fn visibility_index_ranges(
    tokens: &[TokenWithSpan],
    start: usize,
    end: usize,
) -> Vec<(usize, usize)> {
    if token_is_unquoted_word(&tokens[start].token, "CREATE")
        && is_create_table_statement_tokens(tokens, start)
    {
        return create_table_index_item_ranges(tokens, start);
    }
    if token_is_unquoted_word(&tokens[start].token, "CREATE")
        && is_create_index_statement_tokens(tokens, start)
    {
        return vec![(start, end)];
    }
    if token_is_unquoted_word(&tokens[start].token, "ALTER")
        && is_alter_table_statement_tokens(tokens, start)
    {
        return alter_table_index_spec_ranges(tokens, start, end);
    }
    Vec::new()
}

fn create_table_index_item_ranges(tokens: &[TokenWithSpan], start: usize) -> Vec<(usize, usize)> {
    let Some(open) = create_table_affinity_open(tokens, start) else {
        return Vec::new();
    };
    let Some(close) = matching_token_paren(tokens, open) else {
        return Vec::new();
    };
    let mut ranges = Vec::new();
    let mut item_start = open + 1;
    let mut depth = 0i32;
    let mut j = open + 1;
    while j < close {
        match &tokens[j].token {
            Token::LParen => depth += 1,
            Token::RParen => {
                if depth > 0 {
                    depth -= 1;
                }
            }
            Token::Comma if depth == 0 => {
                if create_table_item_is_index(tokens, item_start, j) {
                    ranges.push((item_start, j));
                }
                item_start = j + 1;
            }
            _ => {}
        }
        j += 1;
    }
    if item_start < close && create_table_item_is_index(tokens, item_start, close) {
        ranges.push((item_start, close));
    }
    ranges
}

fn create_table_item_is_index(tokens: &[TokenWithSpan], start: usize, end: usize) -> bool {
    let Some(mut kind) = next_non_trivia_token_before(tokens, start, end) else {
        return false;
    };
    if token_is_unquoted_word(&tokens[kind].token, "CONSTRAINT") {
        let Some(name) = next_non_trivia_token_before(tokens, kind + 1, end) else {
            return false;
        };
        let Some(after) = next_non_trivia_token_before(tokens, name + 1, end) else {
            return false;
        };
        kind = after;
    }
    ["PRIMARY", "UNIQUE", "KEY", "INDEX", "FULLTEXT", "SPATIAL"]
        .iter()
        .any(|keyword| token_is_unquoted_word(&tokens[kind].token, keyword))
}

fn alter_table_index_spec_ranges(
    tokens: &[TokenWithSpan],
    start: usize,
    end: usize,
) -> Vec<(usize, usize)> {
    let body_start = alter_table_body_start_token(tokens, start)
        .unwrap_or(start + 1)
        .min(end);
    let mut ranges = Vec::new();
    let mut item_start = body_start;
    let mut depth = 0i32;
    let mut j = body_start;
    while j < end {
        match &tokens[j].token {
            Token::LParen => depth += 1,
            Token::RParen => {
                if depth > 0 {
                    depth -= 1;
                }
            }
            Token::Comma if depth == 0 => {
                if alter_spec_is_index(tokens, item_start, j) {
                    ranges.push((item_start, j));
                }
                item_start = j + 1;
            }
            _ => {}
        }
        j += 1;
    }
    if item_start < end && alter_spec_is_index(tokens, item_start, end) {
        ranges.push((item_start, end));
    }
    ranges
}

fn alter_spec_is_index(tokens: &[TokenWithSpan], start: usize, end: usize) -> bool {
    let Some(add) = next_non_trivia_token_before(tokens, start, end) else {
        return false;
    };
    if !token_is_unquoted_word(&tokens[add].token, "ADD") {
        return false;
    }
    let Some(mut kind) = next_non_trivia_token_before(tokens, add + 1, end) else {
        return false;
    };
    if token_is_unquoted_word(&tokens[kind].token, "CONSTRAINT") {
        let Some(name) = next_non_trivia_token_before(tokens, kind + 1, end) else {
            return false;
        };
        let Some(after) = next_non_trivia_token_before(tokens, name + 1, end) else {
            return false;
        };
        kind = after;
    }
    ["PRIMARY", "UNIQUE", "KEY", "INDEX", "FULLTEXT", "SPATIAL"]
        .iter()
        .any(|keyword| token_is_unquoted_word(&tokens[kind].token, keyword))
}

/// Index just past a possibly qualified `` `db`.`table` ``-style identifier.
fn qualified_ident_tokens_end(tokens: &[TokenWithSpan], start: usize) -> Option<usize> {
    if !matches!(tokens.get(start)?.token, Token::Word(_)) {
        return None;
    }
    let mut end = start + 1;
    loop {
        let dot = next_non_trivia_token(tokens, end);
        if !matches!(tokens.get(dot).map(|t| &t.token), Some(Token::Period)) {
            return Some(end);
        }
        let next = next_non_trivia_token(tokens, dot + 1);
        if !matches!(tokens.get(next)?.token, Token::Word(_)) {
            return None;
        }
        end = next + 1;
    }
}

/// Split a `/*T![flag] body */` TiDB "T" comment into its flag, body and the
/// body's byte offset inside the comment content.
fn split_tidb_comment_hint(content: &str) -> Option<(&str, &str, usize)> {
    if !content.get(..3)?.eq_ignore_ascii_case("T![") {
        return None;
    }
    let close = content[3..].find(']')? + 3;
    let body_start = close + 1;
    Some((&content[3..close], &content[body_start..], body_start))
}

/// Map a location relative to a hint body onto the enclosing SQL text.
fn map_hint_location(body_start: Location, relative: Location) -> Location {
    if relative.line == 0 || relative.column == 0 {
        return body_start;
    }
    if relative.line == 1 {
        Location::new(body_start.line, body_start.column + relative.column - 1)
    } else {
        Location::new(body_start.line + relative.line - 1, relative.column)
    }
}

/// Re-tokenize the trimmed body of a TiDB T comment, mapping spans back onto
/// the enclosing SQL text so parse errors keep their original location.
fn expand_hint_body_tokens(
    dialect: &TiDBDialect,
    body: &str,
    content: &str,
    body_offset: usize,
    token: &TokenWithSpan,
) -> Result<Vec<TokenWithSpan>, TokenizerError> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Ok(vec![token.clone()]);
    }
    let lead_chars = body[..body.len() - body.trim_start().len()].chars().count();
    let body_col = token.span.start.column
        + 2
        + content[..body_offset].chars().count() as u64
        + lead_chars as u64;
    let body_start = Location::new(token.span.start.line, body_col);
    let mut body_tokens = Tokenizer::new(dialect, trimmed)
        .with_unescape(true)
        .tokenize_with_location()
        .map_err(|mut error| {
            error.location = map_hint_location(body_start, error.location);
            error
        })?;
    for inner in &mut body_tokens {
        inner.span.start = map_hint_location(body_start, inner.span.start);
        inner.span.end = map_hint_location(body_start, inner.span.end);
    }
    Ok(body_tokens)
}

/// Expand TiDB `/*T![flag] body */` comments whose body feeds token-level
/// parsers into real tokens (other MySQL clients ignore the comment, so the
/// syntax stays dialect-only):
/// - `clustered_index` → `CLUSTERED` / `NONCLUSTERED`, consumed by
///   [`normalize_primary_key_clustered_tokens`];
/// - `global_index` → `GLOBAL`, consumed by
///   [`normalize_tidb_table_options_tokens`];
/// - `auto_rand` → the re-tokenized body (`AUTO_RANDOM[(shard[, range])]`),
///   parsed by `TiDBDialect::parse_column_option`;
/// - `affinity` → the re-tokenized body (`AFFINITY='…'`), consumed by
///   [`normalize_affinity_options_tokens`].
fn expand_tidb_comment_hints_tokens(
    dialect: &TiDBDialect,
    tokens: Vec<TokenWithSpan>,
) -> Result<Vec<TokenWithSpan>, TokenizerError> {
    let mut out: Vec<TokenWithSpan> = Vec::with_capacity(tokens.len());
    for token in tokens {
        let Token::Whitespace(Whitespace::MultiLineComment(content)) = &token.token else {
            out.push(token);
            continue;
        };
        let Some((flag, body, body_offset)) = split_tidb_comment_hint(content) else {
            out.push(token);
            continue;
        };
        if flag.eq_ignore_ascii_case("clustered_index") {
            let word = if body.to_ascii_lowercase().contains("nonclustered") {
                "NONCLUSTERED"
            } else {
                "CLUSTERED"
            };
            out.push(replacement_word(word, &token));
            continue;
        }
        if flag.eq_ignore_ascii_case("global_index") {
            out.push(replacement_word("GLOBAL", &token));
            continue;
        }
        if flag.eq_ignore_ascii_case("auto_rand") || flag.eq_ignore_ascii_case("affinity") {
            let mut body_tokens =
                expand_hint_body_tokens(dialect, body, content, body_offset, &token)?;
            out.append(&mut body_tokens);
            continue;
        }
        out.push(token);
    }
    Ok(out)
}

/// Match `CREATE [GLOBAL] [TEMPORARY] TABLE [IF NOT EXISTS] <name> (` and
/// return the index of the column list `(`.
fn create_table_affinity_open(tokens: &[TokenWithSpan], create: usize) -> Option<usize> {
    let mut i = next_non_trivia_token(tokens, create + 1);
    for keyword in ["GLOBAL", "TEMPORARY"] {
        if tokens
            .get(i)
            .is_some_and(|t| token_is_unquoted_word(&t.token, keyword))
        {
            i = next_non_trivia_token(tokens, i + 1);
        }
    }
    if !tokens
        .get(i)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "TABLE"))
    {
        return None;
    }
    i = next_non_trivia_token(tokens, i + 1);
    if tokens
        .get(i)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "IF"))
    {
        i = next_non_trivia_token(tokens, i + 1);
        if tokens
            .get(i)
            .is_some_and(|t| token_is_unquoted_word(&t.token, "NOT"))
        {
            i = next_non_trivia_token(tokens, i + 1);
        }
        if !tokens
            .get(i)
            .is_some_and(|t| token_is_unquoted_word(&t.token, "EXISTS"))
        {
            return None;
        }
        i = next_non_trivia_token(tokens, i + 1);
    }
    let after_name = qualified_ident_tokens_end(tokens, i)?;
    let open = next_non_trivia_token(tokens, after_name);
    matches!(tokens.get(open).map(|t| &t.token), Some(Token::LParen)).then_some(open)
}

/// Read `AFFINITY [=] '<value>'` at `index`; returns the value and the token
/// index right after the string literal.
fn affinity_option_at(tokens: &[TokenWithSpan], index: usize) -> Option<(String, usize)> {
    if !tokens
        .get(index)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "AFFINITY"))
    {
        return None;
    }
    let mut value_index = next_non_trivia_token(tokens, index + 1);
    if matches!(tokens.get(value_index).map(|t| &t.token), Some(Token::Eq)) {
        value_index = next_non_trivia_token(tokens, value_index + 1);
    }
    let value = match &tokens.get(value_index)?.token {
        Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => value.clone(),
        _ => return None,
    };
    Some((value, value_index + 1))
}

/// Strip TiDB `AFFINITY [=] '…'` table options (including those expanded from
/// `/*T![affinity] … */` comments) from `CREATE TABLE` and `ALTER TABLE`
/// statements. `CREATE TABLE` affinities are returned per statement for
/// lowering; `ALTER TABLE` affinities are replaced with a placeholder and
/// returned as [`AlterSpecOverride::SetAffinity`].
fn normalize_affinity_options_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, Vec<Option<String>>, AlterSpecOverrides) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut create_affinities: Vec<Option<String>> = Vec::new();
    let mut overrides = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut stmt_index = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            out.push(token.clone());
            at_statement_start = true;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            let current_index = stmt_index;
            stmt_index += 1;
            if token_is_unquoted_word(&token.token, "CREATE")
                && let Some(open) = create_table_affinity_open(&tokens, i)
                && let Some(close) = matching_token_paren(&tokens, open)
            {
                let stmt_end = tokens[i..]
                    .iter()
                    .position(|t| matches!(t.token, Token::SemiColon))
                    .map_or(tokens.len(), |rel| i + rel);
                let mut removals: Vec<(usize, usize)> = Vec::new();
                let mut affinity = None;
                let mut j = close + 1;
                let mut depth = 0i32;
                while j < stmt_end {
                    match tokens[j].token {
                        Token::LParen => {
                            depth += 1;
                            j += 1;
                            continue;
                        }
                        Token::RParen => {
                            depth -= 1;
                            j += 1;
                            continue;
                        }
                        _ => {}
                    }
                    if depth == 0
                        && let Some((value, after)) = affinity_option_at(&tokens, j)
                    {
                        affinity = Some(value);
                        removals.push((j, after));
                        j = after;
                        continue;
                    }
                    j += 1;
                }
                for (k, token) in tokens.iter().enumerate().take(stmt_end).skip(i) {
                    if !removals.iter().any(|(start, end)| k >= *start && k < *end) {
                        out.push(token.clone());
                    }
                }
                create_affinities.push(affinity);
                i = stmt_end;
                continue;
            }
            if token_is_unquoted_word(&token.token, "ALTER")
                && let Some(table_kw) = {
                    let pos = next_non_trivia_token(&tokens, i + 1);
                    tokens
                        .get(pos)
                        .is_some_and(|t| token_is_unquoted_word(&t.token, "TABLE"))
                        .then_some(pos)
                }
                && let Some(after_stmt) = alter_table_statement_end(&tokens, i)
            {
                let name = next_non_trivia_token(&tokens, table_kw + 1);
                if let Some(after_name) = qualified_ident_tokens_end(&tokens, name) {
                    let stmt_end = after_stmt
                        .checked_sub(1)
                        .filter(|&last| matches!(tokens[last].token, Token::SemiColon))
                        .unwrap_or(after_stmt);
                    let mut replacements: Vec<(usize, usize, Vec<TokenWithSpan>)> = Vec::new();
                    let mut j = after_name;
                    let mut depth = 0i32;
                    let mut spec_start = true;
                    let mut op_index = 0usize;
                    while j < stmt_end {
                        match &tokens[j].token {
                            Token::Whitespace(_) => {
                                j += 1;
                                continue;
                            }
                            Token::LParen => {
                                depth += 1;
                                spec_start = false;
                                j += 1;
                                continue;
                            }
                            Token::RParen => {
                                depth -= 1;
                                j += 1;
                                continue;
                            }
                            Token::Comma if depth == 0 => {
                                spec_start = true;
                                op_index += 1;
                                j += 1;
                                continue;
                            }
                            _ => {}
                        }
                        if spec_start && depth == 0 {
                            spec_start = false;
                            if let Some((value, after)) = affinity_option_at(&tokens, j) {
                                overrides.push((
                                    current_index,
                                    op_index,
                                    AlterSpecOverride::SetAffinity(value),
                                ));
                                let mut placeholder = Vec::new();
                                push_alter_spec_placeholder(&mut placeholder, tokens[j].span);
                                replacements.push((j, after, placeholder));
                                j = after;
                                continue;
                            }
                        }
                        j += 1;
                    }
                    let mut k = i;
                    while k < stmt_end {
                        if let Some((_, end, replacement)) =
                            replacements.iter().find(|(start, _, _)| *start == k)
                        {
                            out.extend(replacement.iter().cloned());
                            k = *end;
                            continue;
                        }
                        out.push(tokens[k].clone());
                        k += 1;
                    }
                    i = stmt_end;
                    continue;
                }
            }
        }
        out.push(token.clone());
        i += 1;
    }
    (out, create_affinities, overrides)
}

fn is_numeric_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// Whether a `Token::HexStringLiteral` was written as `0x...` (rather than
/// the `X'...'` spelling), recovered from the token width.
fn hex_literal_0x_value(token: &TokenWithSpan) -> Option<&str> {
    let Token::HexStringLiteral(value) = &token.token else {
        return None;
    };
    if token.span.start.line != token.span.end.line {
        return None;
    }
    let width = token.span.end.column.checked_sub(token.span.start.column)?;
    (width == value.len() as u64 + 2).then_some(value.as_str())
}

/// Whether the immediately preceding source token ends with a character that
/// keeps a following `1` / `.` from starting a new identifier.
fn token_ends_numeric_ident_or_dot(token: &TokenWithSpan) -> bool {
    match &token.token {
        Token::Word(word) => {
            word.quote_style.is_none()
                && word
                    .value
                    .as_bytes()
                    .last()
                    .is_some_and(|b| is_numeric_ident_byte(*b) || *b == b'.')
        }
        Token::Number(value, _) => value
            .as_bytes()
            .last()
            .is_some_and(|b| is_numeric_ident_byte(*b) || *b == b'.'),
        Token::Period => true,
        Token::HexStringLiteral(_) => hex_literal_0x_value(token).is_some(),
        _ => false,
    }
}

/// Mirrors the old text scanner's `i >= 2 && bytes[i - 2] is [A-Za-z_`]` check
/// for a digit-led identifier directly after `t.`.
fn qualified_after_dot(tokens: &[TokenWithSpan], index: usize) -> bool {
    if index < 2 || !matches!(tokens[index - 1].token, Token::Period) {
        return false;
    }
    match &tokens[index - 2].token {
        Token::Word(word) => {
            word.quote_style.is_some()
                || word
                    .value
                    .as_bytes()
                    .last()
                    .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        }
        _ => false,
    }
}

fn followed_by_sign_and_digit(tokens: &[TokenWithSpan], index: usize) -> bool {
    matches!(
        tokens.get(index).map(|token| &token.token),
        Some(Token::Plus | Token::Minus)
    ) && matches!(
        tokens.get(index + 1).map(|token| &token.token),
        Some(Token::Number(value, _))
            if value
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_digit())
    )
}

fn followed_by_paren_after_spaces(tokens: &[TokenWithSpan], mut index: usize) -> bool {
    while tokens
        .get(index)
        .is_some_and(|token| token_is_plain_space(&token.token))
    {
        index += 1;
    }
    matches!(
        tokens.get(index).map(|token| &token.token),
        Some(Token::LParen)
    )
}

/// MySQL/TiDB identifiers may start with digits (`1e`, `99e`, `123abc`,
/// `1_000`) and decimals may carry a `$name` alias (`.78$123`). sqlparser's
/// numeric-prefix tokenizer splits some of them (`1e` → `Number("1")`,
/// `Word("e")`; `1e5x` → `Number("1e5")`, `Word("x")`; `0x1g` →
/// `HexStringLiteral("1")`, `Word("g")`) and folds others into a single
/// `Word` (`.78$123`). Normalize those sequences on the token stream: quote
/// digit-led identifiers, split `.78$123` back into the number and alias, and
/// keep real numbers, hex/binary literals, exponents, and digit-led function
/// calls untouched.
fn normalize_numeric_prefixed_identifiers_tokens(
    dialect: &TiDBDialect,
    tokens: Vec<TokenWithSpan>,
) -> Vec<TokenWithSpan> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    while i < tokens.len() {
        // `.78$123` was folded into one Word; split the numeric literal from
        // its implicit alias.
        if let Token::Word(word) = &tokens[i].token
            && word.quote_style.is_none()
            && word.value.as_bytes().first() == Some(&b'.')
            && word
                .value
                .as_bytes()
                .get(1)
                .is_some_and(|b| b.is_ascii_digit())
            && (i == 0 || !token_ends_numeric_ident_or_dot(&tokens[i - 1]))
        {
            let value = word.value.clone();
            let bytes = value.as_bytes();
            let mut digits_end = 1;
            while digits_end < bytes.len() && bytes[digits_end].is_ascii_digit() {
                digits_end += 1;
            }
            if digits_end < bytes.len() && is_numeric_ident_byte(bytes[digits_end]) {
                let is_exp = if bytes[digits_end] == b'e' || bytes[digits_end] == b'E' {
                    let mut m = digits_end + 1;
                    if m < bytes.len() && (bytes[m] == b'+' || bytes[m] == b'-') {
                        m += 1;
                    }
                    m < bytes.len() && bytes[m].is_ascii_digit()
                } else {
                    false
                };
                if !is_exp {
                    let span = tokens[i].span;
                    let number_text = &value[..digits_end];
                    let rest_text = &value[digits_end..];
                    let split_loc =
                        Location::new(span.start.line, span.start.column + digits_end as u64);
                    out.push(TokenWithSpan {
                        token: Token::Number(number_text.to_string(), false),
                        span: Span {
                            start: span.start,
                            end: split_loc,
                        },
                    });
                    out.push(TokenWithSpan {
                        token: Token::make_word(rest_text, None),
                        span: Span {
                            start: split_loc,
                            end: span.end,
                        },
                    });
                    i += 1;
                    continue;
                }
            }
        }

        // A `Word` produced from `t.1e+1` folds the exponent sign into the
        // identifier; quote only the identifier prefix and re-tokenize the
        // remainder.
        if let Token::Word(word) = &tokens[i].token
            && word.quote_style.is_none()
            && word
                .value
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_digit())
            && !word.value.bytes().all(is_numeric_ident_byte)
            && qualified_after_dot(&tokens, i)
        {
            let value = word.value.clone();
            let span = tokens[i].span;
            let prefix_len = value
                .bytes()
                .take_while(|b| is_numeric_ident_byte(*b))
                .count();
            let prefix = &value[..prefix_len];
            let tail = &value[prefix_len..];
            let split_loc = Location::new(span.start.line, span.start.column + prefix_len as u64);
            out.push(TokenWithSpan {
                token: Token::make_word(prefix, Some('`')),
                span: Span {
                    start: span.start,
                    end: split_loc,
                },
            });
            match Tokenizer::new(dialect, tail)
                .with_unescape(true)
                .tokenize_with_location()
            {
                Ok(mut tail_tokens) => {
                    for inner in &mut tail_tokens {
                        inner.span.start = map_hint_location(split_loc, inner.span.start);
                        inner.span.end = map_hint_location(split_loc, inner.span.end);
                    }
                    out.append(&mut tail_tokens);
                }
                Err(_) => {
                    out.push(TokenWithSpan {
                        token: Token::make_word(tail, None),
                        span: Span {
                            start: split_loc,
                            end: span.end,
                        },
                    });
                }
            }
            i += 1;
            continue;
        }

        let mut run: Option<(String, usize)> = None;
        match &tokens[i].token {
            Token::Word(word)
                if word.quote_style.is_none()
                    && word
                        .value
                        .as_bytes()
                        .first()
                        .is_some_and(|b| b.is_ascii_digit())
                    && word.value.bytes().all(is_numeric_ident_byte) =>
            {
                run = Some((word.value.clone(), i + 1));
            }
            Token::Number(value, long)
                if !value.is_empty() && value.bytes().all(is_numeric_ident_byte) =>
            {
                let mut text = value.clone();
                if *long {
                    text.push('L');
                }
                run = Some((text, i + 1));
            }
            Token::HexStringLiteral(_) => {
                let follows_word = matches!(
                    tokens.get(i + 1).map(|token| &token.token),
                    Some(Token::Word(word))
                        if word.quote_style.is_none()
                            && !word.value.is_empty()
                            && word.value.bytes().all(is_numeric_ident_byte)
                );
                if (follows_word || qualified_after_dot(&tokens, i))
                    && let Some(value) = hex_literal_0x_value(&tokens[i])
                {
                    run = Some((format!("0x{value}"), i + 1));
                }
            }
            _ => {}
        }

        if let Some((mut text, mut run_end)) = run {
            while let Some(next) = tokens.get(run_end) {
                match &next.token {
                    Token::Word(word)
                        if word.quote_style.is_none()
                            && !word.value.is_empty()
                            && word.value.bytes().all(is_numeric_ident_byte) =>
                    {
                        text.push_str(&word.value);
                        run_end += 1;
                    }
                    _ => break,
                }
            }
            if !text.bytes().all(|b| b.is_ascii_digit()) {
                let qualified = qualified_after_dot(&tokens, i);
                let at_boundary = i == 0 || !token_ends_numeric_ident_or_dot(&tokens[i - 1]);
                let should_quote = if qualified {
                    true
                } else if at_boundary {
                    if followed_by_paren_after_spaces(&tokens, run_end) {
                        false
                    } else {
                        let digits_end = text.bytes().take_while(|b| b.is_ascii_digit()).count();
                        let rest = &text[digits_end..];
                        let is_hex_bin = (text.starts_with("0x") || text.starts_with("0X"))
                            && text[2..]
                                .bytes()
                                .all(|c| c.is_ascii_hexdigit() || c == b'_');
                        let is_bin = (text.starts_with("0b") || text.starts_with("0B"))
                            && text[2..].bytes().all(|c| matches!(c, b'0' | b'1' | b'_'));
                        let is_exp = (rest.starts_with('e') || rest.starts_with('E')) && {
                            let rb = rest.as_bytes();
                            let mut k = 1;
                            if k < rb.len() && (rb[k] == b'+' || rb[k] == b'-') {
                                k += 1;
                            }
                            k < rb.len() && rb[k..].iter().all(|c| c.is_ascii_digit() || *c == b'_')
                        };
                        let is_trailing_exp_sign = (rest == "e" || rest == "E")
                            && followed_by_sign_and_digit(&tokens, run_end);
                        !(is_hex_bin || is_bin || is_exp || is_trailing_exp_sign)
                    }
                } else {
                    false
                };
                if should_quote {
                    out.push(TokenWithSpan {
                        token: Token::make_word(&text, Some('`')),
                        span: Span {
                            start: tokens[i].span.start,
                            end: tokens[run_end - 1].span.end,
                        },
                    });
                    i = run_end;
                    continue;
                }
            }
            out.extend(tokens[i..run_end].iter().cloned());
            i = run_end;
            continue;
        }

        out.push(tokens[i].clone());
        i += 1;
    }
    out
}

fn clustered_keyword(token: &Token) -> Option<bool> {
    if token_is_unquoted_word(token, "CLUSTERED") {
        Some(true)
    } else if token_is_unquoted_word(token, "NONCLUSTERED") {
        Some(false)
    } else {
        None
    }
}

fn record_clustered_override(
    index_overrides: &mut IndexOptionsOverrides,
    inline_overrides: &mut InlinePrimaryKeyOverrides,
    stmt_index: usize,
    ranges: &[(usize, usize)],
    primary_pos: usize,
    clustered: bool,
) {
    if let Some(ordinal) = index_range_ordinal(ranges, primary_pos) {
        merge_index_option_override(index_overrides, stmt_index, ordinal, |ov| {
            if clustered {
                ov.clustered = true;
            } else {
                ov.nonclustered = true;
            }
        });
    } else {
        merge_inline_primary_key_override(inline_overrides, stmt_index, |ov| {
            if clustered {
                ov.clustered = true;
            } else {
                ov.nonclustered = true;
            }
        });
    }
}

/// `ALTER INDEX` takes an identifier; `PRIMARY` is reserved, so TiDB reports
/// a syntax error at that token. Validation stays on the original text; valid
/// `[CLUSTERED|NONCLUSTERED]` suffixes are normalized on the token stream.
fn normalize_primary_key_clustered_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (
    Vec<TokenWithSpan>,
    IndexOptionsOverrides,
    InlinePrimaryKeyOverrides,
) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut index_overrides = Vec::new();
    let mut inline_overrides = Vec::new();
    let mut at_statement_start = true;
    let mut stmt_index = 0usize;
    let mut i = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            out.push(token.clone());
            at_statement_start = true;
            i += 1;
            continue;
        }
        if !at_statement_start {
            out.push(token.clone());
            i += 1;
            continue;
        }
        at_statement_start = false;
        let current_index = stmt_index;
        stmt_index += 1;
        let end = statement_end_token(&tokens, i);
        let ranges = visibility_index_ranges(&tokens, i, end);
        let mut emitted = i;
        let mut j = i;
        while j < end {
            if token_is_unquoted_word(&tokens[j].token, "PRIMARY")
                && let Some(key_idx) = next_non_trivia_token_before(&tokens, j + 1, end)
                && token_is_unquoted_word(&tokens[key_idx].token, "KEY")
                && let Some(after_key) = next_non_trivia_token_before(&tokens, key_idx + 1, end)
            {
                // Column-level `a int PRIMARY KEY CLUSTERED`: no column
                // list, so the flag applies to the inline primary key.
                if let Some(clustered) = clustered_keyword(&tokens[after_key].token) {
                    record_clustered_override(
                        &mut index_overrides,
                        &mut inline_overrides,
                        current_index,
                        &ranges,
                        j,
                        clustered,
                    );
                    out.extend_from_slice(&tokens[emitted..after_key]);
                    out.push(space_token(tokens[after_key].span));
                    emitted = after_key + 1;
                    j = emitted;
                    continue;
                }
                // TiDB allows an index name between `KEY` and the column
                // list (`PRIMARY KEY idx_0 (a, b) NONCLUSTERED`).
                let mut open = after_key;
                if matches!(tokens.get(open).map(|t| &t.token), Some(Token::Word(_)))
                    && let Some(next) = next_non_trivia_token_before(&tokens, open + 1, end)
                {
                    open = next;
                }
                if matches!(tokens.get(open).map(|t| &t.token), Some(Token::LParen))
                    && let Some(close) = matching_token_paren(&tokens, open)
                    && close < end
                    && let Some(after_close) = next_non_trivia_token_before(&tokens, close + 1, end)
                    && let Some(clustered) = clustered_keyword(&tokens[after_close].token)
                {
                    record_clustered_override(
                        &mut index_overrides,
                        &mut inline_overrides,
                        current_index,
                        &ranges,
                        j,
                        clustered,
                    );
                    out.extend_from_slice(&tokens[emitted..after_close]);
                    out.push(space_token(tokens[after_close].span));
                    emitted = after_close + 1;
                    j = emitted;
                    continue;
                }
            }
            j += 1;
        }
        out.extend_from_slice(&tokens[emitted..end]);
        i = end;
    }
    (out, index_overrides, inline_overrides)
}

/// Matching `)` token index for a `(` at `open` in the token stream.
fn matching_token_paren(tokens: &[TokenWithSpan], open: usize) -> Option<usize> {
    let mut depth = 0i32;
    for (j, token) in tokens.iter().enumerate().skip(open) {
        match token.token {
            Token::LParen => depth += 1,
            Token::RParen => {
                depth -= 1;
                if depth == 0 {
                    return Some(j);
                }
            }
            _ => {}
        }
    }
    None
}

/// MySQL `WEIGHT_STRING(expr AS CHAR(n)|BINARY(n))`: sqlparser has no
/// top-level `AS` clause inside a call, so normalize the padding to extra
/// arguments (`WEIGHT_STRING(expr, 'CHAR', n)`) that lowering keeps as a
/// normal call.
fn normalize_weight_string_padding_tokens(tokens: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    while i < tokens.len() {
        if token_is_unquoted_word(&tokens[i].token, "weight_string") {
            let open = next_non_trivia_token(&tokens, i + 1);
            if matches!(tokens.get(open).map(|t| &t.token), Some(Token::LParen))
                && let Some((as_pos, kind_pos, len_open, len_close, call_close)) =
                    weight_string_padding_positions(&tokens, open)
            {
                let mut prefix_end = as_pos;
                while prefix_end > i && matches!(tokens[prefix_end - 1].token, Token::Whitespace(_))
                {
                    prefix_end -= 1;
                }
                out.extend_from_slice(&tokens[i..prefix_end]);
                out.push(TokenWithSpan {
                    token: Token::Comma,
                    span: tokens[as_pos].span,
                });
                out.push(space_token(tokens[as_pos].span));
                let kind = match &tokens[kind_pos].token {
                    Token::Word(word) => word.value.to_ascii_uppercase(),
                    _ => unreachable!(),
                };
                out.push(TokenWithSpan {
                    token: Token::SingleQuotedString(kind),
                    span: tokens[kind_pos].span,
                });
                out.push(TokenWithSpan {
                    token: Token::Comma,
                    span: tokens[kind_pos].span,
                });
                out.push(space_token(tokens[kind_pos].span));
                out.extend_from_slice(&tokens[len_open + 1..len_close]);
                out.push(tokens[call_close].clone());
                i = call_close + 1;
                continue;
            }
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    out
}

/// Locate `AS CHAR|BINARY (n)` trailing a `WEIGHT_STRING(` call: returns the
/// `AS`, kind, length-opening, length-closing and call-closing token indices.
fn weight_string_padding_positions(
    tokens: &[TokenWithSpan],
    open: usize,
) -> Option<(usize, usize, usize, usize, usize)> {
    let mut depth = 0i32;
    let mut as_pos = None;
    let mut call_close = None;
    for (j, token) in tokens.iter().enumerate().skip(open + 1) {
        match &token.token {
            Token::LParen => depth += 1,
            Token::RParen if depth == 0 => {
                call_close = Some(j);
                break;
            }
            Token::RParen => depth -= 1,
            _ if depth == 0 && token_is_unquoted_word(&token.token, "AS") => {
                as_pos = Some(j);
            }
            _ => {}
        }
    }
    let as_pos = as_pos?;
    let call_close = call_close?;
    let kind_pos = next_non_trivia_token(tokens, as_pos + 1);
    if kind_pos >= call_close
        || !(token_is_unquoted_word(&tokens[kind_pos].token, "CHAR")
            || token_is_unquoted_word(&tokens[kind_pos].token, "BINARY"))
    {
        return None;
    }
    let len_open = next_non_trivia_token(tokens, kind_pos + 1);
    if len_open >= call_close || !matches!(tokens[len_open].token, Token::LParen) {
        return None;
    }
    let mut len_depth = 0i32;
    let mut len_close = None;
    for (j, token) in tokens.iter().enumerate().skip(len_open) {
        match &token.token {
            Token::LParen => len_depth += 1,
            Token::RParen => {
                len_depth -= 1;
                if len_depth == 0 {
                    len_close = Some(j);
                    break;
                }
            }
            _ => {}
        }
    }
    let len_close = len_close?;
    if next_non_trivia_token(tokens, len_close + 1) != call_close {
        return None;
    }
    if next_non_trivia_token(tokens, len_open + 1) >= len_close {
        return None;
    }
    Some((as_pos, kind_pos, len_open, len_close, call_close))
}

/// `DROP [GLOBAL] TEMPORARY|TEMP TABLE`: sqlparser has no `GLOBAL` modifier,
/// so normalize both spellings to `DROP TEMPORARY TABLE` and report the
/// per-statement GLOBAL flag for lowering.
fn normalize_drop_global_temporary_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, Vec<bool>) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut flags = Vec::new();
    let mut at_statement_start = true;
    let mut i = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            out.push(token.clone());
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            if token_is_unquoted_word(&token.token, "DROP") {
                let after_drop = next_non_trivia_token(&tokens, i + 1);
                let (global, after_global) = if tokens
                    .get(after_drop)
                    .is_some_and(|t| token_is_unquoted_word(&t.token, "GLOBAL"))
                {
                    (true, next_non_trivia_token(&tokens, after_drop + 1))
                } else {
                    (false, after_drop)
                };
                let temp_tok = tokens.get(after_global).filter(|t| {
                    token_is_unquoted_word(&t.token, "TEMPORARY")
                        || token_is_unquoted_word(&t.token, "TEMP")
                });
                if let Some(temp_tok) = temp_tok {
                    let table_idx = next_non_trivia_token(&tokens, after_global + 1);
                    if tokens
                        .get(table_idx)
                        .is_some_and(|t| token_is_unquoted_word(&t.token, "TABLE"))
                    {
                        flags.push(global);
                        out.push(token.clone());
                        out.push(space_token(temp_tok.span));
                        out.push(replacement_word("TEMPORARY", temp_tok));
                        out.push(space_token(tokens[table_idx].span));
                        out.push(replacement_word("TABLE", &tokens[table_idx]));
                        i = table_idx + 1;
                        continue;
                    }
                }
            }
        }
        out.push(token.clone());
        i += 1;
    }
    (out, flags)
}

/// MySQL `SELECT … INTO OUTFILE|DUMPFILE '<path>'`: sqlparser has no grammar
/// for the clause, so drop `INTO OUTFILE <path>` from the token stream and
/// report the flag for lowering. Only a statement starting with `SELECT` is
/// considered.
fn normalize_into_outfile_tokens(tokens: Vec<TokenWithSpan>) -> (Vec<TokenWithSpan>, bool) {
    let first = next_non_trivia_token(&tokens, 0);
    if !tokens
        .get(first)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "SELECT"))
    {
        return (tokens, false);
    }
    let mut depth = 0i32;
    let mut i = first + 1;
    while i < tokens.len() {
        match &tokens[i].token {
            Token::LParen => depth += 1,
            Token::RParen => depth -= 1,
            Token::SemiColon if depth == 0 => break,
            _ => {}
        }
        if depth == 0
            && token_is_unquoted_word(&tokens[i].token, "INTO")
            && let kw = next_non_trivia_token(&tokens, i + 1)
            && tokens.get(kw).is_some_and(|t| {
                token_is_unquoted_word(&t.token, "OUTFILE")
                    || token_is_unquoted_word(&t.token, "DUMPFILE")
            })
            && let path = next_non_trivia_token(&tokens, kw + 1)
            && matches!(
                tokens.get(path).map(|t| &t.token),
                Some(Token::SingleQuotedString(_) | Token::DoubleQuotedString(_))
            )
        {
            let mut out = Vec::with_capacity(tokens.len());
            out.extend_from_slice(&tokens[..i]);
            out.extend_from_slice(&tokens[path + 1..]);
            return (out, true);
        }
        i += 1;
    }
    (tokens, false)
}

/// `ALTER TABLE <table> COMMENT [=] '<text>'`: sqlparser has no pure table
/// comment spec, so replace the spec with a placeholder and return
/// [`AlterSpecOverride::TableComment`]. Only a statement whose whole spec
/// list is a single `COMMENT` clause is rewritten.
fn normalize_alter_table_comment_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, AlterSpecOverrides) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut overrides = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut stmt_index = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if at_statement_start {
            let current_index = stmt_index;
            stmt_index += 1;
            at_statement_start = false;
            if token_is_unquoted_word(&token.token, "ALTER")
                && let Some((table_end, value_pos)) = alter_table_comment_value(&tokens, i)
                && let Token::SingleQuotedString(text) = &tokens[value_pos].token
            {
                out.extend_from_slice(&tokens[i..=table_end]);
                let span = token.span;
                out.push(space_token(span));
                push_alter_spec_placeholder(&mut out, span);
                overrides.push((
                    current_index,
                    0,
                    AlterSpecOverride::TableComment(text.clone()),
                ));
                i = value_pos + 1;
                continue;
            }
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
        }
        out.push(token.clone());
        i += 1;
    }
    (out, overrides)
}

/// Match `ALTER TABLE <table> COMMENT [=] '<text>'` with nothing else in the
/// statement; returns the last table-name token index and the string position.
fn alter_table_comment_value(tokens: &[TokenWithSpan], alter: usize) -> Option<(usize, usize)> {
    let table_kw = next_non_trivia_token(tokens, alter + 1);
    if !tokens
        .get(table_kw)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "TABLE"))
    {
        return None;
    }
    let mut table_end = next_non_trivia_token(tokens, table_kw + 1);
    tokens
        .get(table_end)
        .and_then(|t| token_ident_value(&t.token))?;
    let dot = next_non_trivia_token(tokens, table_end + 1);
    if matches!(tokens.get(dot).map(|t| &t.token), Some(Token::Period)) {
        let second = next_non_trivia_token(tokens, dot + 1);
        tokens
            .get(second)
            .and_then(|t| token_ident_value(&t.token))?;
        table_end = second;
    }
    let comment = next_non_trivia_token(tokens, table_end + 1);
    if !tokens
        .get(comment)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "COMMENT"))
    {
        return None;
    }
    let mut value = next_non_trivia_token(tokens, comment + 1);
    if matches!(tokens.get(value).map(|t| &t.token), Some(Token::Eq)) {
        value = next_non_trivia_token(tokens, value + 1);
    }
    if !matches!(
        tokens.get(value).map(|t| &t.token),
        Some(Token::SingleQuotedString(_))
    ) {
        return None;
    }
    let tail = next_non_trivia_token(tokens, value + 1);
    if tail < tokens.len() && !matches!(tokens[tail].token, Token::SemiColon | Token::EOF) {
        return None;
    }
    Some((table_end, value))
}

/// `ALTER TABLE` table options TiDB accepts in the spec list
/// (`engine=innodb, ROW_FORMAT=DYNAMIC, …`); sqlparser only knows DDL ops.
pub(crate) const ALTER_TABLE_OPTION_KEYWORDS: &[&str] = &[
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

/// TiDB accepts table options mixed into an `ALTER TABLE` spec list
/// (`MODIFY COLUMN …, COMMENT = 'x', CHARSET = utf8mb4`); sqlparser only knows
/// DDL operations. Replace each option spec with a placeholder and return
/// [`AlterSpecOverride::TableOption`]. Whole-option statements are handled by
/// `extract_alter_partitions` / `normalize_alter_table_comment_tokens`.
fn normalize_alter_table_mixed_options_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, AlterSpecOverrides) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut overrides = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut stmt_index = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            out.push(token.clone());
            at_statement_start = true;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            let current_index = stmt_index;
            stmt_index += 1;
            if token_is_unquoted_word(&token.token, "ALTER")
                && let Some((end, rewritten, specs)) =
                    rewrite_alter_table_mixed_specs(&tokens, i, token.span)
            {
                out.extend(rewritten);
                overrides.extend(
                    specs
                        .into_iter()
                        .map(|(spec_index, ov)| (current_index, spec_index, ov)),
                );
                i = end;
                continue;
            }
        }
        out.push(token.clone());
        i += 1;
    }
    (out, overrides)
}

/// Rewrite a mixed `ALTER TABLE` spec list starting at the `ALTER` token
/// `alter`. Returns the statement end (the `;` index or token count), the
/// replacement tokens for the whole statement, and the spec-indexed overrides.
fn rewrite_alter_table_mixed_specs(
    tokens: &[TokenWithSpan],
    alter: usize,
    span: sqlparser::tokenizer::Span,
) -> Option<MixedAlterSpecsRewrite> {
    let table_kw = next_non_trivia_token(tokens, alter + 1);
    if !tokens
        .get(table_kw)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "TABLE"))
    {
        return None;
    }
    let name_start = next_non_trivia_token(tokens, table_kw + 1);
    let after_table = qualified_ident_tokens_end(tokens, name_start)?;
    let stmt_end = tokens[after_table..]
        .iter()
        .position(|t| matches!(t.token, Token::SemiColon))
        .map_or(tokens.len(), |rel| after_table + rel);
    let specs = &tokens[after_table..stmt_end];
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (idx, token) in specs.iter().enumerate() {
        match token.token {
            Token::LParen => depth += 1,
            Token::RParen => depth -= 1,
            Token::Comma if depth == 0 => {
                ranges.push((start, idx));
                start = idx + 1;
            }
            _ => {}
        }
    }
    if specs[start..]
        .iter()
        .any(|t| !matches!(t.token, Token::Whitespace(_)))
    {
        ranges.push((start, specs.len()));
    }
    if ranges.len() < 2 {
        return None;
    }
    let mut parts: Vec<Vec<TokenWithSpan>> = Vec::new();
    let mut overrides: Vec<(usize, AlterSpecOverride)> = Vec::new();
    let mut changed = false;
    for (start, end) in ranges {
        let item = &specs[start..end];
        if let Some(options) = parse_alter_table_options_tokens(item) {
            changed = true;
            for (name, value) in options {
                let spec_index = parts.len();
                let mut placeholder = Vec::new();
                push_alter_spec_placeholder(&mut placeholder, span);
                parts.push(placeholder);
                overrides.push((spec_index, AlterSpecOverride::TableOption { name, value }));
            }
        } else {
            let first = next_non_trivia_token(item, 0);
            let last = item
                .iter()
                .rposition(|t| !matches!(t.token, Token::Whitespace(_)));
            match last {
                Some(last) if first <= last => parts.push(item[first..=last].to_vec()),
                _ => parts.push(Vec::new()),
            }
        }
    }
    if !changed {
        return None;
    }
    let mut out = tokens[alter..after_table].to_vec();
    out.push(space_token(span));
    for (idx, part) in parts.into_iter().enumerate() {
        if idx > 0 {
            out.push(TokenWithSpan {
                token: Token::Comma,
                span,
            });
            out.push(space_token(span));
        }
        out.extend(part);
    }
    Some((stmt_end, out, overrides))
}

/// Parse one comma-separated `ALTER TABLE` spec item as a list of table
/// options (`DEFAULT COLLATE x CHARSET y …`), mirroring the text
/// `parse_alter_table_options` helper on the token stream.
fn parse_alter_table_options_tokens(tokens: &[TokenWithSpan]) -> Option<Vec<(String, String)>> {
    let mut options = Vec::new();
    let mut pos = next_non_trivia_token(tokens, 0);
    if pos >= tokens.len() {
        return None;
    }
    loop {
        if token_is_unquoted_word(&tokens[pos].token, "DEFAULT") {
            pos = next_non_trivia_token(tokens, pos + 1);
        }
        let name_token = tokens.get(pos)?;
        let mut name = alter_table_option_name(&name_token.token)?;
        let mut next = next_non_trivia_token(tokens, pos + 1);
        if name.eq_ignore_ascii_case("CHARACTER")
            && tokens
                .get(next)
                .is_some_and(|t| token_is_unquoted_word(&t.token, "SET"))
        {
            name = "CHARSET".to_string();
            next = next_non_trivia_token(tokens, next + 1);
        }
        if !ALTER_TABLE_OPTION_KEYWORDS
            .iter()
            .any(|kw| kw.eq_ignore_ascii_case(&name))
        {
            return None;
        }
        if matches!(tokens.get(next).map(|t| &t.token), Some(Token::Eq)) {
            next = next_non_trivia_token(tokens, next + 1);
        }
        let (value, after_value) = alter_table_option_value_tokens(tokens, next)?;
        options.push((name.to_ascii_uppercase(), value));
        pos = next_non_trivia_token(tokens, after_value);
        if pos >= tokens.len() {
            break;
        }
    }
    (!options.is_empty()).then_some(options)
}

/// Unquoted or backtick-quoted option name (the text helper trimmed backticks
/// but kept other quote styles, which then failed the keyword check).
fn alter_table_option_name(token: &Token) -> Option<String> {
    match token {
        Token::Word(word) if word.quote_style.is_none() || word.quote_style == Some('`') => {
            Some(word.value.clone())
        }
        _ => None,
    }
}

/// Read one `ALTER TABLE` option value off the token stream: a quoted string,
/// a parenthesized list, or bare tokens up to the next whitespace. Returns the
/// raw value spelling and the token index after it.
fn alter_table_option_value_tokens(
    tokens: &[TokenWithSpan],
    start: usize,
) -> Option<(String, usize)> {
    let first = tokens.get(start)?;
    match &first.token {
        Token::SingleQuotedString(value) => {
            Some((format!("'{}'", value.replace('\'', "''")), start + 1))
        }
        Token::DoubleQuotedString(value) => {
            Some((format!("\"{}\"", value.replace('"', "\"\"")), start + 1))
        }
        Token::Word(word) if word.quote_style == Some('`') => {
            Some((format!("`{}`", word.value), start + 1))
        }
        Token::LParen => {
            let close = matching_token_paren(tokens, start)?;
            let mut text = String::new();
            for token in &tokens[start..=close] {
                text.push_str(&token.token.to_string());
            }
            Some((text, close + 1))
        }
        _ => {
            let mut end = start + 1;
            while end < tokens.len() && !matches!(tokens[end].token, Token::Whitespace(_)) {
                end += 1;
            }
            let mut text = String::new();
            for token in &tokens[start..end] {
                text.push_str(&token.token.to_string());
            }
            (!text.is_empty()).then_some((text, end))
        }
    }
}

/// TiDB `ALTER TABLE …` operation shapes sqlparser lacks, carried out-of-band
/// keyed by `(statement ordinal, operation ordinal)`.
pub(crate) enum AlterSpecOverride {
    RenameIndex { old_name: String, new_name: String },
    AlterCheck { name: String, enforced: bool },
    AlterIndexVisibility { name: String, invisible: bool },
    SetAffinity(String),
    TableComment(String),
    TableOption { name: String, value: String },
    HypoTiFlashReplica(u8),
}

/// `(statement ordinal, operation ordinal, override)` overrides collected by
/// the `ALTER TABLE` normalization passes.
type AlterSpecOverrides = Vec<(usize, usize, AlterSpecOverride)>;

/// `(statement end, rewritten tokens, spec-indexed overrides)` returned by the
/// mixed `ALTER TABLE` option rewrite.
type MixedAlterSpecsRewrite = (usize, Vec<TokenWithSpan>, Vec<(usize, AlterSpecOverride)>);

/// TiDB `ALTER TABLE …` spec forms sqlparser lacks, normalized at the token
/// level into a plain `ALGORITHM = DEFAULT` placeholder and recorded as an
/// [`AlterSpecOverride`] keyed by statement and operation ordinal:
/// - `RENAME INDEX|KEY old TO new` → `RenameIndex`;
/// - `ALTER CONSTRAINT name [NOT] ENFORCED` → `AlterCheck`;
/// - `ALTER INDEX name [IN]VISIBLE` → `AlterIndexVisibility` (unquoted
///   `PRIMARY` is rejected before parsing, so it is left untouched here).
fn normalize_alter_spec_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, AlterSpecOverrides) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut overrides = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut stmt_index = 0usize;
    let mut current_index = 0usize;
    let mut spec_index = 0usize;
    let mut paren_depth = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            spec_index = 0;
            paren_depth = 0;
            out.push(token.clone());
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            current_index = stmt_index;
            stmt_index += 1;
        }
        match token.token {
            Token::Comma if paren_depth == 0 => spec_index += 1,
            Token::LParen => paren_depth += 1,
            Token::RParen => paren_depth = paren_depth.saturating_sub(1),
            _ => {}
        }
        if token_is_unquoted_word(&token.token, "RENAME") {
            let op = next_non_trivia_token(&tokens, i + 1);
            let is_index = tokens.get(op).is_some_and(|t| {
                token_is_unquoted_word(&t.token, "INDEX") || token_is_unquoted_word(&t.token, "KEY")
            });
            if is_index {
                let old_pos = next_non_trivia_token(&tokens, op + 1);
                let to_pos = next_non_trivia_token(&tokens, old_pos + 1);
                let new_pos = next_non_trivia_token(&tokens, to_pos + 1);
                if tokens
                    .get(to_pos)
                    .is_some_and(|t| token_is_unquoted_word(&t.token, "TO"))
                    && let (Some(old_name), Some(new_name)) = (
                        tokens
                            .get(old_pos)
                            .and_then(|t| token_ident_value(&t.token)),
                        tokens
                            .get(new_pos)
                            .and_then(|t| token_ident_value(&t.token)),
                    )
                    && !old_name.is_empty()
                    && !new_name.is_empty()
                {
                    overrides.push((
                        current_index,
                        spec_index,
                        AlterSpecOverride::RenameIndex { old_name, new_name },
                    ));
                    push_alter_spec_placeholder(&mut out, token.span);
                    i = new_pos + 1;
                    continue;
                }
            }
        } else if token_is_unquoted_word(&token.token, "ALTER") {
            let op = next_non_trivia_token(&tokens, i + 1);
            if tokens
                .get(op)
                .is_some_and(|t| token_is_unquoted_word(&t.token, "CONSTRAINT"))
            {
                let name_pos = next_non_trivia_token(&tokens, op + 1);
                let name = tokens
                    .get(name_pos)
                    .and_then(|t| token_ident_value(&t.token));
                if let Some(name) = name
                    && !name.is_empty()
                {
                    let mode_pos = next_non_trivia_token(&tokens, name_pos + 1);
                    let (enforced, last) = if tokens
                        .get(mode_pos)
                        .is_some_and(|t| token_is_unquoted_word(&t.token, "NOT"))
                    {
                        let enforced = next_non_trivia_token(&tokens, mode_pos + 1);
                        if tokens
                            .get(enforced)
                            .is_some_and(|t| token_is_unquoted_word(&t.token, "ENFORCED"))
                        {
                            (Some(false), enforced)
                        } else {
                            (None, mode_pos)
                        }
                    } else if tokens
                        .get(mode_pos)
                        .is_some_and(|t| token_is_unquoted_word(&t.token, "ENFORCED"))
                    {
                        (Some(true), mode_pos)
                    } else {
                        (None, mode_pos)
                    };
                    if let Some(enforced) = enforced {
                        overrides.push((
                            current_index,
                            spec_index,
                            AlterSpecOverride::AlterCheck { name, enforced },
                        ));
                        push_alter_spec_placeholder(&mut out, token.span);
                        i = last + 1;
                        continue;
                    }
                }
            } else if tokens
                .get(op)
                .is_some_and(|t| token_is_unquoted_word(&t.token, "INDEX"))
            {
                let name_pos = next_non_trivia_token(&tokens, op + 1);
                let name_tok = tokens.get(name_pos);
                let name = name_tok.and_then(|t| token_ident_value(&t.token));
                let unquoted_primary = name_tok.is_some_and(|t| {
                    matches!(&t.token, Token::Word(word)
                        if word.quote_style.is_none()
                            && word.value.eq_ignore_ascii_case("PRIMARY"))
                });
                if let Some(name) = name
                    && !name.is_empty()
                    && !unquoted_primary
                {
                    let vis_pos = next_non_trivia_token(&tokens, name_pos + 1);
                    let invisible = tokens.get(vis_pos).and_then(|t| {
                        if token_is_unquoted_word(&t.token, "INVISIBLE") {
                            Some(true)
                        } else if token_is_unquoted_word(&t.token, "VISIBLE") {
                            Some(false)
                        } else {
                            None
                        }
                    });
                    if let Some(invisible) = invisible {
                        overrides.push((
                            current_index,
                            spec_index,
                            AlterSpecOverride::AlterIndexVisibility { name, invisible },
                        ));
                        push_alter_spec_placeholder(&mut out, token.span);
                        i = vis_pos + 1;
                        continue;
                    }
                }
            }
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    (out, overrides)
}

/// MySQL's tokenizer folds `@` into unquoted identifiers, so `DEFINER =
/// user@host` arrives as one `Word` (`user@host`), `` `user`@host `` loses its
/// `@` into the host word (`@host`), and `user@%` splits before `%`. Normalize
/// the account back into `user` `@` `host` tokens so sqlparser yields
/// `UserHost`; already-separate account tokens are left untouched.
fn normalize_definer_accounts_tokens(tokens: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    while i < tokens.len() {
        if token_is_unquoted_word(&tokens[i].token, "DEFINER") {
            let eq = next_non_trivia_token(&tokens, i + 1);
            if matches!(tokens.get(eq).map(|t| &t.token), Some(Token::Eq)) {
                let user_pos = next_non_trivia_token(&tokens, eq + 1);
                if let Some((rewritten, end)) = rewrite_definer_account_tokens(&tokens, user_pos) {
                    out.extend_from_slice(&tokens[i..user_pos]);
                    out.extend(rewritten);
                    i = end;
                    continue;
                }
            }
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    out
}

fn definer_account_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$' | '%' | '.' | '-')
}

fn definer_account_word(value: &str, span: sqlparser::tokenizer::Span) -> TokenWithSpan {
    TokenWithSpan {
        token: Token::make_word(value, Some('`')),
        span,
    }
}

/// One contiguous unquoted piece of an account name (`user@127.0.0.1` splits
/// into `Word("user@127")`, `.`, `Number("0")`, …).
fn definer_account_piece(token: &Token) -> Option<String> {
    match token {
        Token::Word(word) if word.quote_style.is_none() => {
            let value = word.value.as_str();
            (!value.is_empty() && value.chars().all(definer_account_char))
                .then(|| value.to_string())
        }
        Token::Number(value, _) if !value.is_empty() && value.chars().all(definer_account_char) => {
            Some(value.clone())
        }
        Token::Period => Some(".".to_string()),
        Token::Minus => Some("-".to_string()),
        Token::Mod => Some("%".to_string()),
        _ => None,
    }
}

/// Append contiguous unquoted account tokens (no whitespace between) to
/// `initial`; returns the value and the index past the consumed tokens.
fn definer_account_continuation(
    tokens: &[TokenWithSpan],
    mut pos: usize,
    initial: &str,
) -> (String, usize) {
    let mut value = initial.to_string();
    while let Some(piece) = tokens
        .get(pos)
        .and_then(|t| definer_account_piece(&t.token))
    {
        value.push_str(&piece);
        pos += 1;
    }
    (value, pos)
}

fn definer_host_is_quoted(token: &Token) -> bool {
    matches!(
        token,
        Token::SingleQuotedString(_) | Token::DoubleQuotedString(_)
    ) || matches!(token, Token::Word(word) if word.quote_style.is_some())
}

fn definer_quote_unquoted(token: &TokenWithSpan) -> TokenWithSpan {
    match &token.token {
        Token::Word(word) if word.quote_style.is_none() => {
            definer_account_word(&word.value, token.span)
        }
        _ => token.clone(),
    }
}

fn rewrite_definer_account_tokens(
    tokens: &[TokenWithSpan],
    user_pos: usize,
) -> Option<(Vec<TokenWithSpan>, usize)> {
    let user_tok = tokens.get(user_pos)?;
    let user_span = user_tok.span;
    match &user_tok.token {
        Token::Word(word) if word.quote_style.is_none() => {
            let value = word.value.as_str();
            if let Some(at) = value.find('@') {
                let user = &value[..at];
                let rest = &value[at + 1..];
                if user.is_empty() || !user.chars().all(definer_account_char) {
                    return None;
                }
                let mut rewritten = vec![
                    definer_account_word(user, user_span),
                    TokenWithSpan {
                        token: Token::AtSign,
                        span: user_span,
                    },
                ];
                if !rest.is_empty() {
                    if !rest.chars().all(definer_account_char) {
                        return None;
                    }
                    let (host, end) = definer_account_continuation(tokens, user_pos + 1, rest);
                    rewritten.push(definer_account_word(&host, user_span));
                    return Some((rewritten, end));
                }
                // `user@` followed by the host (possibly quoted, possibly
                // separated by whitespace): `user@'h'`, `user@%`, `user@ h`.
                let host_pos = next_non_trivia_token(tokens, user_pos + 1);
                let host_tok = tokens.get(host_pos)?;
                if definer_host_is_quoted(&host_tok.token) {
                    rewritten.push(host_tok.clone());
                    return Some((rewritten, host_pos + 1));
                }
                let initial = definer_account_piece(&host_tok.token)?;
                let (host, end) = definer_account_continuation(tokens, host_pos + 1, &initial);
                rewritten.push(definer_account_word(&host, host_tok.span));
                return Some((rewritten, end));
            }
            // Unquoted user word without `@`: the separator may have been
            // swallowed into the next word (`user @host`), or the account may
            // have no host at all (`DEFINER = CURRENT_USER`).
            rewrite_definer_separate_account(tokens, user_pos, user_tok)
        }
        Token::Word(_) | Token::SingleQuotedString(_) | Token::DoubleQuotedString(_) => {
            rewrite_definer_separate_account(tokens, user_pos, user_tok)
        }
        _ => None,
    }
}

/// `user` `AtSign` `host` account where the separator tokens are present but
/// the tokenizer may have folded `@` into the host word (`'user'@host` /
/// `` `user`@host `` becomes `'user'`, `@host`). Also quotes punctuation hosts
/// (`%`) and dotted unquoted hosts that sqlparser would split into a qualified
/// name. Ordinary identifier hosts parse as-is and are left untouched.
fn rewrite_definer_separate_account(
    tokens: &[TokenWithSpan],
    user_pos: usize,
    user_tok: &TokenWithSpan,
) -> Option<(Vec<TokenWithSpan>, usize)> {
    let sep = next_non_trivia_token(tokens, user_pos + 1);
    let sep_tok = tokens.get(sep)?;
    if matches!(sep_tok.token, Token::AtSign) {
        let host_pos = next_non_trivia_token(tokens, sep + 1);
        let host_tok = tokens.get(host_pos)?;
        if definer_host_is_quoted(&host_tok.token) {
            return None;
        }
        let initial = definer_account_piece(&host_tok.token)?;
        let (host, end) = definer_account_continuation(tokens, host_pos + 1, &initial);
        // A lone unquoted identifier host (`user @ host`) already parses.
        if end == host_pos + 1 && matches!(host_tok.token, Token::Word(_)) {
            return None;
        }
        return Some((
            vec![
                definer_quote_unquoted(user_tok),
                sep_tok.clone(),
                definer_account_word(&host, host_tok.span),
            ],
            end,
        ));
    }
    // The tokenizer folds `@` into the host word (`'user'@host`, `user @host`).
    if let Token::Word(word) = &sep_tok.token
        && word.quote_style.is_none()
        && let Some(host_inline) = word.value.strip_prefix('@')
    {
        if host_inline.is_empty() || !host_inline.chars().all(definer_account_char) {
            return None;
        }
        let (host, end) = definer_account_continuation(tokens, sep + 1, host_inline);
        return Some((
            vec![
                definer_quote_unquoted(user_tok),
                TokenWithSpan {
                    token: Token::AtSign,
                    span: sep_tok.span,
                },
                definer_account_word(&host, sep_tok.span),
            ],
            end,
        ));
    }
    None
}

/// Strip MySQL parenthesized table refs that are not subqueries.
/// `FROM (t)`, `FROM (t a, t2 b)`, `FROM (t JOIN t2)` → unwrapped for
/// sqlparser, which only accepts parens around a join expression.
fn normalize_mysql_paren_from_tokens(tokens: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    while i < tokens.len() {
        if token_is_unquoted_word(&tokens[i].token, "FROM") {
            out.push(tokens[i].clone());
            i += 1;
            loop {
                let open = next_non_trivia_token(&tokens, i);
                if !matches!(tokens.get(open).map(|t| &t.token), Some(Token::LParen)) {
                    break;
                }
                let Some(close) = matching_token_paren(&tokens, open) else {
                    break;
                };
                let inner = &tokens[open + 1..close];
                // Derived table / subquery — leave parentheses alone.
                if paren_inner_is_derived(inner) {
                    break;
                }
                // A parenthesized join expression keeps its grouping: the
                // alias/join operands inside are rewritten by the normal scan.
                if paren_inner_has_top_level_join(inner) {
                    out.extend_from_slice(&tokens[i..=open]);
                    i = open + 1;
                    break;
                }
                out.extend_from_slice(&tokens[i..open]);
                // A parenthesized table list that is a JOIN operand keeps its
                // grouping: `(t3, t4) LEFT JOIN (t1, t2)` is not the same as
                // `t3, t4 LEFT JOIN t1, t2`. Nest it as CROSS JOINs instead.
                // A single table needs no grouping, and sqlparser's NestedJoin
                // requires a join inside the parens, so unwrap it.
                if follows_join_keyword_tokens(&tokens, close + 1) {
                    match cross_join_comma_list_tokens(inner) {
                        Some(body) => {
                            out.push(tokens[open].clone());
                            out.extend(body);
                            out.push(tokens[close].clone());
                        }
                        None => out.extend(inner.iter().cloned()),
                    }
                } else {
                    out.extend(inner.iter().cloned());
                }
                i = close + 1;
                // Continue unwrapping `((t))`.
            }
            continue;
        }
        if token_is_unquoted_word(&tokens[i].token, "JOIN") {
            let prev = tokens[..i]
                .iter()
                .rev()
                .find(|t| !matches!(t.token, Token::Whitespace(_)));
            let is_for = prev.is_some_and(|t| token_is_unquoted_word(&t.token, "FOR"));
            out.push(tokens[i].clone());
            i += 1;
            if is_for {
                continue;
            }
            let open = next_non_trivia_token(&tokens, i);
            if matches!(tokens.get(open).map(|t| &t.token), Some(Token::LParen))
                && let Some(close) = matching_token_paren(&tokens, open)
            {
                let inner = &tokens[open + 1..close];
                if !paren_inner_is_derived(inner) {
                    // MySQL allows a table alias inside the parens
                    // (`JOIN (t0 AS ref_1) ON …`); sqlparser only takes
                    // the alias after the closing paren.
                    if paren_inner_has_top_level_join(inner) {
                        out.extend_from_slice(&tokens[i..=open]);
                        i = open + 1;
                        continue;
                    }
                    out.extend_from_slice(&tokens[i..open]);
                    if let Some(body) = cross_join_comma_list_tokens(inner) {
                        out.push(tokens[open].clone());
                        out.extend(body);
                        out.push(tokens[close].clone());
                    } else {
                        out.extend(inner.iter().cloned());
                    }
                    i = close + 1;
                    continue;
                }
            }
            continue;
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    out
}

fn paren_inner_is_derived(inner: &[TokenWithSpan]) -> bool {
    let first = next_non_trivia_token(inner, 0);
    if inner.get(first).is_some_and(|t| {
        ["SELECT", "WITH", "VALUES", "TABLE"]
            .iter()
            .any(|kw| token_is_unquoted_word(&t.token, kw))
    }) {
        return true;
    }
    top_level_keyword_tokens(inner, &["UNION"])
}

fn paren_inner_has_top_level_join(inner: &[TokenWithSpan]) -> bool {
    top_level_keyword_tokens(inner, &["JOIN", "STRAIGHT_JOIN"])
}

fn top_level_keyword_tokens(inner: &[TokenWithSpan], keywords: &[&str]) -> bool {
    let mut depth = 0i32;
    for token in inner {
        match token.token {
            Token::LParen => depth += 1,
            Token::RParen => depth -= 1,
            _ => {
                if depth == 0
                    && keywords
                        .iter()
                        .any(|kw| token_is_unquoted_word(&token.token, kw))
                {
                    return true;
                }
            }
        }
    }
    false
}

/// True when the next token after a parenthesized table group starts a JOIN.
fn follows_join_keyword_tokens(tokens: &[TokenWithSpan], pos: usize) -> bool {
    let after = next_non_trivia_token(tokens, pos);
    tokens.get(after).is_some_and(|t| {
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
        .any(|kw| token_is_unquoted_word(&t.token, kw))
    })
}

/// Rewrite a top-level comma table list into explicit CROSS JOINs so it can be
/// nested in parentheses: `t1, t2` → `t1 CROSS JOIN t2`. Returns `None` when
/// the tokens have no top-level comma (single table).
fn cross_join_comma_list_tokens(inner: &[TokenWithSpan]) -> Option<Vec<TokenWithSpan>> {
    let mut out = Vec::with_capacity(inner.len());
    let mut depth = 0i32;
    let mut replaced = false;
    for token in inner {
        match token.token {
            Token::LParen => {
                depth += 1;
                out.push(token.clone());
            }
            Token::RParen => {
                depth -= 1;
                out.push(token.clone());
            }
            Token::Comma if depth == 0 => {
                out.push(replacement_word("CROSS", token));
                out.push(space_token(token.span));
                out.push(replacement_word("JOIN", token));
                replaced = true;
            }
            _ => out.push(token.clone()),
        }
    }
    replaced.then_some(out)
}

/// Unwrap `((SELECT …) UNION [ALL] (SELECT …))` → `(SELECT … UNION [ALL] SELECT …)`
/// so sqlparser accepts the derived table (TiDB/MySQL allow the parenthesized
/// form). Comments/spacing between the arm parentheses and the set operator are
/// dropped with them; arm bodies keep their original tokens and spans.
fn normalize_mysql_union_derived_parens_tokens(tokens: Vec<TokenWithSpan>) -> Vec<TokenWithSpan> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    while i < tokens.len() {
        if matches!(tokens[i].token, Token::LParen)
            && let Some((end, rewritten)) = rewrite_union_derived_tokens(&tokens, i)
        {
            out.extend(rewritten);
            i = end;
            continue;
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    out
}

/// If the `(` token at `outer_open` opens `((SELECT …) UNION [ALL|DISTINCT]
/// (SELECT …))`, return the token index after the closing paren and the
/// rewritten tokens with the arm parentheses removed.
fn rewrite_union_derived_tokens(
    tokens: &[TokenWithSpan],
    outer_open: usize,
) -> Option<(usize, Vec<TokenWithSpan>)> {
    let outer_close = matching_token_paren(tokens, outer_open)?;
    let arm1_open = next_non_trivia_token(tokens, outer_open + 1);
    if !matches!(tokens.get(arm1_open).map(|t| &t.token), Some(Token::LParen)) {
        return None;
    }
    let arm1_close = matching_token_paren(tokens, arm1_open)?;
    if arm1_close >= outer_close {
        return None;
    }
    let sel1 = next_non_trivia_token(tokens, arm1_open + 1);
    if sel1 >= arm1_close || !token_is_unquoted_word(&tokens[sel1].token, "SELECT") {
        return None;
    }
    let union_pos = next_non_trivia_token(tokens, arm1_close + 1);
    if union_pos >= outer_close || !token_is_unquoted_word(&tokens[union_pos].token, "UNION") {
        return None;
    }
    let after_union = next_non_trivia_token(tokens, union_pos + 1);
    let (all_pos, next_pos) = if tokens
        .get(after_union)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "ALL"))
    {
        (
            Some(after_union),
            next_non_trivia_token(tokens, after_union + 1),
        )
    } else if tokens
        .get(after_union)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "DISTINCT"))
    {
        (None, next_non_trivia_token(tokens, after_union + 1))
    } else {
        (None, after_union)
    };
    if next_pos >= outer_close
        || !matches!(tokens.get(next_pos).map(|t| &t.token), Some(Token::LParen))
    {
        return None;
    }
    let arm2_close = matching_token_paren(tokens, next_pos)?;
    if arm2_close >= outer_close {
        return None;
    }
    let sel2 = next_non_trivia_token(tokens, next_pos + 1);
    if sel2 >= arm2_close || !token_is_unquoted_word(&tokens[sel2].token, "SELECT") {
        return None;
    }
    if next_non_trivia_token(tokens, arm2_close + 1) != outer_close {
        return None;
    }
    let span = tokens[outer_open].span;
    let mut rewritten = Vec::with_capacity(outer_close - outer_open + 1);
    rewritten.push(tokens[outer_open].clone());
    rewritten.push(space_token(span));
    rewritten.extend(tokens[arm1_open + 1..arm1_close].iter().cloned());
    rewritten.push(space_token(span));
    rewritten.push(tokens[union_pos].clone());
    if let Some(all_pos) = all_pos {
        rewritten.push(space_token(span));
        rewritten.push(tokens[all_pos].clone());
    }
    rewritten.push(space_token(span));
    rewritten.extend(tokens[next_pos + 1..arm2_close].iter().cloned());
    rewritten.push(space_token(span));
    rewritten.push(tokens[outer_close].clone());
    Some((outer_close + 1, rewritten))
}

/// Strip MySQL `WITH [CASCADED|LOCAL] CHECK OPTION` from the end of each
/// `CREATE ... VIEW` statement and record the option (`CASCADED` when omitted),
/// one entry per CREATE VIEW statement in statement order. sqlparser comments
/// on the clause but does not capture it.
fn normalize_view_check_option_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, Vec<Option<String>>) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut opts = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            out.push(token.clone());
            at_statement_start = true;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            if token_is_unquoted_word(&token.token, "CREATE") {
                let stmt_end = tokens[i..]
                    .iter()
                    .position(|t| matches!(t.token, Token::SemiColon))
                    .map_or(tokens.len(), |rel| i + rel);
                if let Some((cut, opt)) = strip_view_check_option_tokens(&tokens[i..stmt_end]) {
                    out.extend(tokens[i..i + cut].iter().cloned());
                    opts.push(opt);
                    i = stmt_end;
                    continue;
                }
            }
        }
        out.push(token.clone());
        i += 1;
    }
    (out, opts)
}

/// For a `CREATE ... VIEW` statement slice, return the token index where the
/// body ends (the stripped suffix start when a check option is present, or the
/// slice length otherwise) plus the recorded option. Returns `None` when the
/// statement is not a CREATE VIEW.
fn strip_view_check_option_tokens(stmt: &[TokenWithSpan]) -> Option<(usize, Option<String>)> {
    let view_seen = stmt.iter().any(|token| {
        !matches!(token.token, Token::Whitespace(_)) && token_is_unquoted_word(&token.token, "VIEW")
    });
    if !view_seen {
        return None;
    }
    let Some(opt) = trailing_view_check_option(stmt) else {
        return Some((stmt.len(), None));
    };
    // Walk back past trailing trivia and match `WITH [CASCADED|LOCAL] CHECK
    // OPTION`; the suffix starts at the `WITH` token.
    let end = stmt
        .iter()
        .rposition(|t| !matches!(t.token, Token::Whitespace(_)))?;
    let check = prev_non_trivia_token(stmt, end)?;
    let prev = prev_non_trivia_token(stmt, check)?;
    let mut start = if token_is_unquoted_word(&stmt[prev].token, "WITH") {
        prev
    } else {
        prev_non_trivia_token(stmt, prev)?
    };
    // Trim whitespace before the suffix so the body does not keep a dangling
    // space; comments after the suffix are not trivia and stay for sqlparser.
    while start > 0 && matches!(stmt[start - 1].token, Token::Whitespace(_)) {
        start -= 1;
    }
    Some((start, Some(opt)))
}

/// `CASCADED` / `LOCAL` when the slice ends in `WITH [CASCADED|LOCAL] CHECK
/// OPTION` (bare `WITH CHECK OPTION` defaults to `CASCADED`).
fn trailing_view_check_option(stmt: &[TokenWithSpan]) -> Option<String> {
    let end = stmt
        .iter()
        .rposition(|t| !matches!(t.token, Token::Whitespace(_)))?;
    if !token_is_unquoted_word(&stmt[end].token, "OPTION") {
        return None;
    }
    let check = prev_non_trivia_token(stmt, end)?;
    if !token_is_unquoted_word(&stmt[check].token, "CHECK") {
        return None;
    }
    let prev = prev_non_trivia_token(stmt, check)?;
    if token_is_unquoted_word(&stmt[prev].token, "WITH") {
        return Some("CASCADED".to_string());
    }
    let mode = if token_is_unquoted_word(&stmt[prev].token, "CASCADED") {
        "CASCADED"
    } else if token_is_unquoted_word(&stmt[prev].token, "LOCAL") {
        "LOCAL"
    } else {
        return None;
    };
    let with = prev_non_trivia_token(stmt, prev)?;
    if !token_is_unquoted_word(&stmt[with].token, "WITH") {
        return None;
    }
    Some(mode.to_string())
}

/// Strip TiDB `PLACEMENT POLICY [=] <name>` from CREATE TABLE and record the
/// policy per CREATE TABLE for lowering (`TableInfo.placement_policy`).
fn normalize_create_table_placement_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, Vec<Option<String>>) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut policies: Vec<Option<String>> = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut in_create_table = false;
    let mut depth = 0i32;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            in_create_table = false;
            depth = 0;
            out.push(token.clone());
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            if token_is_unquoted_word(&token.token, "CREATE") {
                let mut p = next_non_trivia_token(&tokens, i + 1);
                if tokens
                    .get(p)
                    .is_some_and(|t| token_is_unquoted_word(&t.token, "GLOBAL"))
                {
                    p = next_non_trivia_token(&tokens, p + 1);
                }
                if tokens
                    .get(p)
                    .is_some_and(|t| token_is_unquoted_word(&t.token, "TEMPORARY"))
                {
                    p = next_non_trivia_token(&tokens, p + 1);
                }
                if tokens
                    .get(p)
                    .is_some_and(|t| token_is_unquoted_word(&t.token, "TABLE"))
                {
                    in_create_table = true;
                    policies.push(None);
                }
            }
        }
        if in_create_table {
            match token.token {
                Token::LParen => depth += 1,
                Token::RParen => depth -= 1,
                _ if depth == 0 && token_is_unquoted_word(&token.token, "PLACEMENT") => {
                    let policy = next_non_trivia_token(&tokens, i + 1);
                    if tokens
                        .get(policy)
                        .is_some_and(|t| token_is_unquoted_word(&t.token, "POLICY"))
                    {
                        let mut value_idx = next_non_trivia_token(&tokens, policy + 1);
                        if tokens
                            .get(value_idx)
                            .is_some_and(|t| matches!(t.token, Token::Eq))
                        {
                            value_idx = next_non_trivia_token(&tokens, value_idx + 1);
                        }
                        let value = tokens.get(value_idx).and_then(|t| match &t.token {
                            Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => {
                                Some(value.clone())
                            }
                            Token::Word(word) => Some(word.value.clone()),
                            Token::Number(value, _) => Some(value.clone()),
                            _ => None,
                        });
                        if let Some(value) = value {
                            if let Some(slot) = policies.last_mut() {
                                *slot = Some(value);
                            }
                            i = value_idx + 1;
                            continue;
                        }
                    }
                }
                _ => {}
            }
        }
        out.push(token.clone());
        i += 1;
    }
    (out, policies)
}

/// Keywords that start a table-level constraint inside the column list.
fn starts_table_constraint_word(word: &str) -> bool {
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

/// Identifier value for a token that can name a column or CHECK constraint.
fn check_name_token_value(token: &Token) -> Option<String> {
    match token {
        Token::Word(word) => Some(word.value.clone()),
        Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => Some(value.clone()),
        Token::Number(value, _) if !value.is_empty() => Some(value.clone()),
        _ => None,
    }
}

/// Remove a trailing `CONSTRAINT [name]` from a column definition's kept
/// tokens, matching the old text scanner's `trailing_constraint` rules.
fn strip_trailing_check_constraint(kept: &mut Vec<TokenWithSpan>) -> Option<String> {
    let mut end = kept.len();
    while end > 0 && token_is_plain_space(&kept[end - 1].token) {
        end -= 1;
    }
    if end == 0 {
        return None;
    }
    if token_is_unquoted_word(&kept[end - 1].token, "CONSTRAINT") {
        kept.truncate(end - 1);
        return None;
    }
    let name = check_name_token_value(&kept[end - 1].token)?;
    let mut before = end - 1;
    while before > 0 && token_is_plain_space(&kept[before - 1].token) {
        before -= 1;
    }
    if before > 0 && token_is_unquoted_word(&kept[before - 1].token, "CONSTRAINT") {
        kept.truncate(before - 1);
        return Some(name);
    }
    None
}

/// A CHECK constraint extracted from a definition: constraint name, expression
/// text and whether it is `ENFORCED`.
type ExtractedCheck = (Option<String>, String, bool);

/// Strip every `[CONSTRAINT [name]] CHECK (expr) [NOT] ENFORCED` from one
/// column definition's tokens, returning the remaining tokens and the
/// constraints in order.
fn strip_checks_from_def_tokens(
    sql: &str,
    tokens: &[TokenWithSpan],
    def_start: usize,
    def_end: usize,
) -> (Vec<TokenWithSpan>, Vec<ExtractedCheck>) {
    let mut kept = Vec::new();
    let mut checks = Vec::new();
    let mut i = def_start;
    while i < def_end {
        if token_is_unquoted_word(&tokens[i].token, "CHECK") {
            let open = next_non_trivia_token(tokens, i + 1);
            if open < def_end
                && matches!(tokens.get(open).map(|t| &t.token), Some(Token::LParen))
                && let Some(close) = matching_token_paren(tokens, open)
                && close < def_end
            {
                let expr =
                    token_range_source_text(sql, tokens, open + 1, close).unwrap_or_default();
                let mut enforced = true;
                let mut end_idx = close + 1;
                while end_idx < def_end && token_is_plain_space(&tokens[end_idx].token) {
                    end_idx += 1;
                }
                let after = next_non_trivia_token(tokens, end_idx);
                if tokens
                    .get(after)
                    .is_some_and(|t| token_is_unquoted_word(&t.token, "NOT"))
                {
                    let after_not = next_non_trivia_token(tokens, after + 1);
                    if tokens
                        .get(after_not)
                        .is_some_and(|t| token_is_unquoted_word(&t.token, "ENFORCED"))
                    {
                        enforced = false;
                        end_idx = after_not + 1;
                    }
                } else if tokens
                    .get(after)
                    .is_some_and(|t| token_is_unquoted_word(&t.token, "ENFORCED"))
                {
                    end_idx = after + 1;
                }
                while end_idx < def_end && token_is_plain_space(&tokens[end_idx].token) {
                    end_idx += 1;
                }
                let name = strip_trailing_check_constraint(&mut kept);
                while kept.last().is_some_and(|t| token_is_plain_space(&t.token)) {
                    kept.pop();
                }
                checks.push((name, expr, enforced));
                i = end_idx;
                continue;
            }
        }
        kept.push(tokens[i].clone());
        i += 1;
    }
    (kept, checks)
}

/// Leading identifier of a column definition (the column name, unqualified),
/// reading dotted chains like the old byte scanner.
fn column_def_name_tokens(tokens: &[TokenWithSpan]) -> Option<String> {
    let first = next_non_trivia_token(tokens, 0);
    let mut name = check_name_token_value(&tokens.get(first)?.token)?;
    let mut i = first + 1;
    loop {
        let dot = next_non_trivia_token(tokens, i);
        if !matches!(tokens.get(dot).map(|t| &t.token), Some(Token::Period)) {
            break;
        }
        let next = next_non_trivia_token(tokens, dot + 1);
        name = check_name_token_value(&tokens.get(next)?.token)?;
        i = next + 1;
    }
    (!name.is_empty()).then_some(name)
}

/// Strip MySQL/TiDB `CHECK (expr) [NOT] ENFORCED` definitions from a CREATE
/// TABLE column list on the token stream. Returns the parsed constraints plus
/// the rebuilt inner column-list tokens when a rebuild is needed.
fn normalize_create_table_checks_inner(
    sql: &str,
    tokens: &[TokenWithSpan],
    open: usize,
    close: usize,
) -> (Vec<CheckDef>, Option<Vec<TokenWithSpan>>) {
    let inner_start = open + 1;
    let inner_end = close;
    let mut defs: Vec<(usize, usize)> = Vec::new();
    let mut commas: Vec<TokenWithSpan> = Vec::new();
    let mut depth = 0i32;
    let mut start = inner_start;
    for (idx, token) in tokens.iter().enumerate().take(inner_end).skip(inner_start) {
        match &token.token {
            Token::LParen => depth += 1,
            Token::RParen => depth -= 1,
            Token::Comma if depth == 0 => {
                defs.push((start, idx));
                commas.push(token.clone());
                start = idx + 1;
            }
            _ => {}
        }
    }
    defs.push((start, inner_end));

    let mut checks = Vec::new();
    let mut kept_defs: Vec<Vec<TokenWithSpan>> = Vec::new();
    let total_defs = defs.len();
    for (def_start, def_end) in defs {
        if !tokens[def_start..def_end]
            .iter()
            .any(|t| !token_is_plain_space(&t.token))
        {
            continue;
        }
        let first_word = tokens[def_start..def_end]
            .iter()
            .find(|t| !matches!(t.token, Token::Whitespace(_)))
            .and_then(|t| match &t.token {
                Token::Word(word) => Some(word.value.clone()),
                _ => None,
            });
        let (kept, def_checks) = strip_checks_from_def_tokens(sql, tokens, def_start, def_end);
        if !def_checks.is_empty() {
            let column = if first_word
                .as_deref()
                .is_some_and(starts_table_constraint_word)
            {
                None
            } else {
                column_def_name_tokens(&kept)
            };
            for (name, expr, enforced) in def_checks {
                checks.push(CheckDef {
                    name: name.filter(|n| !n.is_empty()),
                    expr,
                    enforced,
                    column: column.clone(),
                });
            }
        }
        if kept.iter().any(|t| !token_is_plain_space(&t.token)) {
            kept_defs.push(kept);
        }
    }

    if checks.is_empty() && kept_defs.len() == total_defs {
        return (checks, None);
    }
    let mut new_inner = Vec::new();
    for (idx, def) in kept_defs.into_iter().enumerate() {
        if idx > 0 {
            let span = commas
                .get(idx - 1)
                .map_or(tokens[open].span, |comma| comma.span);
            new_inner.push(TokenWithSpan {
                token: Token::Comma,
                span,
            });
        }
        new_inner.extend(def);
    }
    (checks, Some(new_inner))
}

/// Recognize a statement-initial `CREATE [GLOBAL] [TEMPORARY] TABLE`.
fn is_create_table_statement_tokens(tokens: &[TokenWithSpan], create: usize) -> bool {
    let mut i = next_non_trivia_token(tokens, create + 1);
    if tokens
        .get(i)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "GLOBAL"))
    {
        i = next_non_trivia_token(tokens, i + 1);
    }
    if tokens
        .get(i)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "TEMPORARY"))
    {
        i = next_non_trivia_token(tokens, i + 1);
    }
    tokens
        .get(i)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "TABLE"))
}

/// Strip MySQL/TiDB `CHECK (expr) [NOT] ENFORCED` constraints from CREATE
/// TABLE definitions on the token stream, recording them per CREATE TABLE for
/// lowering (`TableInfo.checks`). sqlparser has no MySQL CHECK form.
fn normalize_create_table_checks_tokens(
    sql: &str,
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, Vec<Vec<CheckDef>>) {
    let mut replacements: Vec<(usize, usize, Vec<TokenWithSpan>)> = Vec::new();
    let mut create_checks: Vec<Vec<CheckDef>> = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            if token_is_unquoted_word(&token.token, "CREATE")
                && is_create_table_statement_tokens(&tokens, i)
            {
                let mut checks = Vec::new();
                if let Some(open) = create_table_affinity_open(&tokens, i)
                    && let Some(close) = matching_token_paren(&tokens, open)
                {
                    let (inner_checks, new_inner) =
                        normalize_create_table_checks_inner(sql, &tokens, open, close);
                    checks = inner_checks;
                    if let Some(new_inner) = new_inner {
                        replacements.push((open + 1, close, new_inner));
                    }
                }
                create_checks.push(checks);
            }
        }
        i += 1;
    }
    if replacements.is_empty() {
        return (tokens, create_checks);
    }
    let mut out = Vec::with_capacity(tokens.len());
    let mut replacements = replacements.into_iter().peekable();
    let mut i = 0usize;
    while i < tokens.len() {
        if let Some(&(start, _, _)) = replacements.peek()
            && start == i
        {
            let (_, end, inner) = replacements.next().expect("peeked replacement");
            out.extend(inner);
            i = end;
            continue;
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    (out, create_checks)
}

#[derive(Default)]
pub(crate) struct TidbTableOptionExtras {
    pub shard_row_id_bits: Option<u32>,
    pub pre_split_regions: Option<u32>,
    pub auto_id_cache: Option<String>,
    pub auto_random_base: Option<i64>,
    pub partial_index_predicates: Vec<(String, String)>,
    pub index_option_overrides: IndexOptionsOverrides,
    pub inline_primary_key_overrides: InlinePrimaryKeyOverrides,
    pub error: Option<Error>,
}

#[derive(Clone, Copy)]
enum TidbTableOptionKind {
    PreSplitRegions,
    ShardRowIdBits,
    AutoIdCache,
    AutoRandomBase,
}

fn tidb_table_option_kind(token: &Token) -> Option<TidbTableOptionKind> {
    if token_is_unquoted_word(token, "PRE_SPLIT_REGIONS") {
        Some(TidbTableOptionKind::PreSplitRegions)
    } else if token_is_unquoted_word(token, "SHARD_ROW_ID_BITS") {
        Some(TidbTableOptionKind::ShardRowIdBits)
    } else if token_is_unquoted_word(token, "AUTO_ID_CACHE") {
        Some(TidbTableOptionKind::AutoIdCache)
    } else if token_is_unquoted_word(token, "AUTO_RANDOM_BASE") {
        Some(TidbTableOptionKind::AutoRandomBase)
    } else {
        None
    }
}

fn tidb_table_option_value(
    tokens: &[TokenWithSpan],
    index: usize,
    stop: usize,
) -> Option<(usize, String)> {
    let mut j = next_non_trivia_token(tokens, index + 1);
    if j >= stop {
        return None;
    }
    if matches!(tokens.get(j).map(|t| &t.token), Some(Token::Eq)) {
        j = next_non_trivia_token(tokens, j + 1);
        if j >= stop {
            return None;
        }
    }
    match tokens.get(j).map(|t| &t.token) {
        Some(Token::Number(value, _))
            if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) =>
        {
            Some((j, value.clone()))
        }
        _ => None,
    }
}

fn partial_index_name_piece(token: &Token) -> Option<String> {
    match token {
        Token::Word(word) => Some(word.value.clone()),
        Token::LParen => Some("(".to_string()),
        Token::RParen => Some(")".to_string()),
        Token::Comma => Some(",".to_string()),
        Token::Number(value, _) => Some(value.clone()),
        Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => Some(value.clone()),
        _ => None,
    }
}

fn partial_index_name_tokens(tokens: &[TokenWithSpan], start: usize, end: usize) -> Option<String> {
    let mut pieces = Vec::new();
    for token in &tokens[start..end] {
        if matches!(token.token, Token::Whitespace(_)) {
            continue;
        }
        if let Some(piece) = partial_index_name_piece(&token.token) {
            pieces.push(piece);
        }
    }
    let keyword = pieces.iter().position(|piece| {
        piece.eq_ignore_ascii_case("key") || piece.eq_ignore_ascii_case("index")
    })?;
    if keyword > 0 && pieces[keyword - 1].eq_ignore_ascii_case("primary") {
        return Some("PRIMARY".to_string());
    }
    let open = keyword
        + 1
        + pieces[keyword + 1..]
            .iter()
            .position(|piece| piece == "(")?;
    if open > keyword + 1 {
        return Some(pieces[keyword + 1].clone());
    }
    let first = pieces.get(open + 1)?;
    if first == "(" {
        Some("expression_index".to_string())
    } else {
        Some(first.clone())
    }
}

fn item_mentions_primary_key_tokens(tokens: &[TokenWithSpan], start: usize, end: usize) -> bool {
    let mut prev_primary = false;
    for token in &tokens[start..end] {
        if matches!(token.token, Token::Whitespace(_)) {
            continue;
        }
        if token_is_unquoted_word(&token.token, "PRIMARY") {
            prev_primary = true;
            continue;
        }
        if prev_primary && token_is_unquoted_word(&token.token, "KEY") {
            return true;
        }
        prev_primary = false;
    }
    false
}

/// Whether an inline column definition carries a primary key before `end`,
/// accepting the `KEY` column option synonym (`a INT KEY GLOBAL`).
fn item_mentions_inline_primary_key_tokens(
    tokens: &[TokenWithSpan],
    start: usize,
    end: usize,
) -> bool {
    item_mentions_primary_key_tokens(tokens, start, end)
        || tokens[start..end]
            .iter()
            .any(|token| token_is_unquoted_word(&token.token, "KEY"))
}

fn last_significant_token(tokens: &[TokenWithSpan]) -> Option<&TokenWithSpan> {
    tokens
        .iter()
        .rev()
        .find(|token| !matches!(token.token, Token::Whitespace(_)))
}

fn last_significant_is_rparen(tokens: &[TokenWithSpan]) -> bool {
    last_significant_token(tokens).is_some_and(|token| matches!(token.token, Token::RParen))
}

fn last_significant_is_global_anchor(tokens: &[TokenWithSpan]) -> bool {
    last_significant_token(tokens).is_some_and(|token| {
        matches!(token.token, Token::RParen)
            || token_is_unquoted_word(&token.token, "KEY")
            || token_is_unquoted_word(&token.token, "CLUSTERED")
            || token_is_unquoted_word(&token.token, "NONCLUSTERED")
    })
}

fn push_partial_index_predicate(
    sql: &str,
    tokens: &[TokenWithSpan],
    item_start: usize,
    where_idx: usize,
    pred_end: usize,
    extras: &mut TidbTableOptionExtras,
) {
    let first = next_non_trivia_token(tokens, where_idx + 1);
    if first >= pred_end {
        return;
    }
    let last = pred_end - 1;
    let Some(predicate) = token_range_source_text_trimmed(sql, tokens, first, last) else {
        return;
    };
    if let Some(name) = partial_index_name_tokens(tokens, item_start, where_idx) {
        extras.partial_index_predicates.push((name, predicate));
    }
}

fn statement_end_token(tokens: &[TokenWithSpan], start: usize) -> usize {
    tokens[start..]
        .iter()
        .position(|token| matches!(token.token, Token::SemiColon))
        .map_or(tokens.len(), |rel| start + rel)
}

fn is_alter_table_statement_tokens(tokens: &[TokenWithSpan], alter: usize) -> bool {
    let table = next_non_trivia_token(tokens, alter + 1);
    tokens
        .get(table)
        .is_some_and(|token| token_is_unquoted_word(&token.token, "TABLE"))
}

fn is_create_index_statement_tokens(tokens: &[TokenWithSpan], create: usize) -> bool {
    let mut i = next_non_trivia_token(tokens, create + 1);
    if tokens
        .get(i)
        .is_some_and(|token| token_is_unquoted_word(&token.token, "UNIQUE"))
    {
        i = next_non_trivia_token(tokens, i + 1);
    }
    tokens
        .get(i)
        .is_some_and(|token| token_is_unquoted_word(&token.token, "INDEX"))
}

fn alter_table_body_start_token(tokens: &[TokenWithSpan], alter: usize) -> Option<usize> {
    let table = next_non_trivia_token(tokens, alter + 1);
    if !tokens
        .get(table)
        .is_some_and(|token| token_is_unquoted_word(&token.token, "TABLE"))
    {
        return None;
    }
    let name_start = next_non_trivia_token(tokens, table + 1);
    let after_name = qualified_ident_tokens_end(tokens, name_start)?;
    Some(next_non_trivia_token(tokens, after_name))
}

fn alter_predicate_end_token(tokens: &[TokenWithSpan], where_idx: usize, end: usize) -> usize {
    let mut depth = 0i32;
    let mut j = where_idx + 1;
    while j < end {
        match &tokens[j].token {
            Token::LParen => depth += 1,
            Token::RParen => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            Token::Comma if depth == 0 => break,
            _ => {}
        }
        j += 1;
    }
    j
}

#[allow(clippy::too_many_arguments)]
fn normalize_create_table_item_tokens(
    sql: &str,
    tokens: &[TokenWithSpan],
    start: usize,
    end: usize,
    stmt_index: usize,
    item_index_ranges: &[(usize, usize)],
    out: &mut Vec<TokenWithSpan>,
    extras: &mut TidbTableOptionExtras,
) {
    let mut depth = 0i32;
    let mut j = start;
    while j < end {
        let token = &tokens[j];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            j += 1;
            continue;
        }
        match &token.token {
            Token::LParen => {
                depth += 1;
                out.push(token.clone());
                j += 1;
                continue;
            }
            Token::RParen => {
                if depth > 0 {
                    depth -= 1;
                }
                out.push(token.clone());
                j += 1;
                continue;
            }
            _ => {}
        }
        if token_is_unquoted_word(&token.token, "WHERE")
            && depth == 0
            && last_significant_is_rparen(out)
        {
            push_partial_index_predicate(sql, tokens, start, j, end, extras);
            return;
        }
        if token_is_unquoted_word(&token.token, "LOCAL") && last_significant_is_rparen(out) {
            out.push(space_token(token.span));
            j += 1;
            continue;
        }
        if token_is_unquoted_word(&token.token, "CLUSTERED")
            || token_is_unquoted_word(&token.token, "NONCLUSTERED")
        {
            if item_mentions_primary_key_tokens(tokens, start, j) {
                out.push(token.clone());
            } else {
                out.push(space_token(token.span));
            }
            j += 1;
            continue;
        }
        if token_is_unquoted_word(&token.token, "GLOBAL") {
            if last_significant_is_global_anchor(out) {
                if let Some(ordinal) = index_range_ordinal(item_index_ranges, j) {
                    merge_index_option_override(
                        &mut extras.index_option_overrides,
                        stmt_index,
                        ordinal,
                        |ov| ov.global = true,
                    );
                } else if item_mentions_inline_primary_key_tokens(tokens, start, j) {
                    merge_inline_primary_key_override(
                        &mut extras.inline_primary_key_overrides,
                        stmt_index,
                        |ov| ov.global = true,
                    );
                }
                out.push(space_token(token.span));
            } else {
                out.push(token.clone());
            }
            j += 1;
            continue;
        }
        out.push(token.clone());
        j += 1;
    }
}

fn normalize_create_table_tail_tokens(
    tokens: &[TokenWithSpan],
    start: usize,
    end: usize,
    out: &mut Vec<TokenWithSpan>,
    extras: &mut TidbTableOptionExtras,
) {
    let mut j = start;
    while j < end {
        let token = &tokens[j];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            j += 1;
            continue;
        }
        if let Some(kind) = tidb_table_option_kind(&token.token)
            && let Some((num_idx, raw)) = tidb_table_option_value(tokens, j, end)
        {
            match kind {
                TidbTableOptionKind::PreSplitRegions => {
                    extras.pre_split_regions = Some(raw.parse::<u32>().unwrap_or(0));
                }
                TidbTableOptionKind::ShardRowIdBits => {
                    extras.shard_row_id_bits = Some(raw.parse::<u32>().unwrap_or(0));
                }
                TidbTableOptionKind::AutoIdCache => {
                    extras.auto_id_cache = Some(raw);
                }
                TidbTableOptionKind::AutoRandomBase => {
                    extras.auto_random_base = Some(raw.parse::<i64>().unwrap_or(0));
                }
            }
            out.push(space_token(token.span));
            j = num_idx + 1;
            continue;
        }
        out.push(token.clone());
        j += 1;
    }
}

fn normalize_create_table_statement_tokens(
    sql: &str,
    tokens: &[TokenWithSpan],
    start: usize,
    end: usize,
    stmt_index: usize,
    out: &mut Vec<TokenWithSpan>,
    extras: &mut TidbTableOptionExtras,
) {
    let index_ranges = create_table_index_item_ranges(tokens, start);
    let Some(open) = create_table_affinity_open(tokens, start) else {
        out.extend_from_slice(&tokens[start..end]);
        return;
    };
    let Some(close) = matching_token_paren(tokens, open) else {
        out.extend_from_slice(&tokens[start..end]);
        return;
    };
    out.extend_from_slice(&tokens[start..=open]);
    let mut item_start = open + 1;
    let mut depth = 0i32;
    let mut j = open + 1;
    while j < close {
        match &tokens[j].token {
            Token::LParen => depth += 1,
            Token::RParen => {
                if depth > 0 {
                    depth -= 1;
                }
            }
            Token::Comma if depth == 0 => {
                normalize_create_table_item_tokens(
                    sql,
                    tokens,
                    item_start,
                    j,
                    stmt_index,
                    &index_ranges,
                    out,
                    extras,
                );
                out.push(tokens[j].clone());
                item_start = j + 1;
            }
            _ => {}
        }
        j += 1;
    }
    if item_start <= close {
        normalize_create_table_item_tokens(
            sql,
            tokens,
            item_start,
            close,
            stmt_index,
            &index_ranges,
            out,
            extras,
        );
    }
    out.push(tokens[close].clone());
    normalize_create_table_tail_tokens(tokens, close + 1, end, out, extras);
}

fn normalize_create_index_statement_tokens(
    tokens: &[TokenWithSpan],
    start: usize,
    end: usize,
    stmt_index: usize,
    out: &mut Vec<TokenWithSpan>,
    extras: &mut TidbTableOptionExtras,
) {
    let mut j = start;
    while j < end {
        let token = &tokens[j];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            j += 1;
            continue;
        }
        if token_is_unquoted_word(&token.token, "LOCAL") && last_significant_is_rparen(out) {
            out.push(space_token(token.span));
            j += 1;
            continue;
        }
        if token_is_unquoted_word(&token.token, "CLUSTERED")
            || token_is_unquoted_word(&token.token, "NONCLUSTERED")
        {
            out.push(space_token(token.span));
            j += 1;
            continue;
        }
        if token_is_unquoted_word(&token.token, "GLOBAL") {
            if last_significant_is_global_anchor(out) {
                merge_index_option_override(
                    &mut extras.index_option_overrides,
                    stmt_index,
                    0,
                    |ov| ov.global = true,
                );
                out.push(space_token(token.span));
            } else {
                out.push(token.clone());
            }
            j += 1;
            continue;
        }
        out.push(token.clone());
        j += 1;
    }
}

fn normalize_alter_table_statement_tokens(
    sql: &str,
    tokens: &[TokenWithSpan],
    start: usize,
    end: usize,
    stmt_index: usize,
    out: &mut Vec<TokenWithSpan>,
    extras: &mut TidbTableOptionExtras,
) {
    for j in start..end {
        if token_is_unquoted_word(&tokens[j].token, "PRE_SPLIT_REGIONS")
            && tidb_table_option_value(tokens, j, end).is_some()
        {
            extras.error = Some(Error::new(
                ERR_UNSUPPORTED_DDL_OPERATION,
                "This type of ALTER TABLE is currently unsupported",
            ));
            return;
        }
    }
    let index_ranges = alter_table_index_spec_ranges(tokens, start, end);
    let body_start = alter_table_body_start_token(tokens, start)
        .unwrap_or_else(|| next_non_trivia_token(tokens, start + 1));
    let mut item_start = body_start;
    let mut depth = 0i32;
    let mut j = start;
    while j < end {
        let token = &tokens[j];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            j += 1;
            continue;
        }
        match &token.token {
            Token::LParen => {
                depth += 1;
                out.push(token.clone());
                j += 1;
                continue;
            }
            Token::RParen => {
                if depth > 0 {
                    depth -= 1;
                }
                out.push(token.clone());
                j += 1;
                continue;
            }
            Token::Comma if depth == 0 => {
                out.push(token.clone());
                if j >= body_start {
                    item_start = j + 1;
                }
                j += 1;
                continue;
            }
            _ => {}
        }
        if token_is_unquoted_word(&token.token, "WHERE")
            && depth == 0
            && j >= body_start
            && last_significant_is_rparen(out)
        {
            let pred_end = alter_predicate_end_token(tokens, j, end);
            push_partial_index_predicate(sql, tokens, item_start, j, pred_end, extras);
            j = pred_end;
            continue;
        }
        if token_is_unquoted_word(&token.token, "LOCAL") && last_significant_is_rparen(out) {
            out.push(space_token(token.span));
            j += 1;
            continue;
        }
        if token_is_unquoted_word(&token.token, "CLUSTERED")
            || token_is_unquoted_word(&token.token, "NONCLUSTERED")
        {
            if j >= body_start && item_mentions_primary_key_tokens(tokens, item_start, j) {
                out.push(token.clone());
            } else {
                out.push(space_token(token.span));
            }
            j += 1;
            continue;
        }
        if token_is_unquoted_word(&token.token, "GLOBAL") {
            if last_significant_is_global_anchor(out) {
                if let Some(ordinal) = index_range_ordinal(&index_ranges, j) {
                    merge_index_option_override(
                        &mut extras.index_option_overrides,
                        stmt_index,
                        ordinal,
                        |ov| ov.global = true,
                    );
                } else if j >= body_start
                    && item_mentions_inline_primary_key_tokens(tokens, item_start, j)
                {
                    merge_inline_primary_key_override(
                        &mut extras.inline_primary_key_overrides,
                        stmt_index,
                        |ov| ov.global = true,
                    );
                }
                out.push(space_token(token.span));
            } else {
                out.push(token.clone());
            }
            j += 1;
            continue;
        }
        out.push(token.clone());
        j += 1;
    }
}

/// Normalize TiDB/MySQL `CREATE TABLE` / `CREATE INDEX` / `ALTER TABLE`
/// extensions sqlparser rejects, on the token stream:
/// - TiDB table options `PRE_SPLIT_REGIONS`, `SHARD_ROW_ID_BITS`,
///   `AUTO_ID_CACHE`, `AUTO_RANDOM_BASE` (extracted for lowering);
/// - partial-index `WHERE <predicate>` clauses (recorded per index name);
/// - non-primary `CLUSTERED` / `NONCLUSTERED`, `LOCAL`, and `GLOBAL` index
///   options (the latter recorded in structured index overrides).
fn normalize_tidb_table_options_tokens(
    sql: &str,
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, TidbTableOptionExtras) {
    let mut extras = TidbTableOptionExtras::default();
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut stmt_index = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            out.push(token.clone());
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            let current_index = stmt_index;
            stmt_index += 1;
            if token_is_unquoted_word(&token.token, "CREATE")
                && is_create_table_statement_tokens(&tokens, i)
            {
                let end = statement_end_token(&tokens, i);
                normalize_create_table_statement_tokens(
                    sql,
                    &tokens,
                    i,
                    end,
                    current_index,
                    &mut out,
                    &mut extras,
                );
                i = end;
                continue;
            }
            if token_is_unquoted_word(&token.token, "CREATE")
                && is_create_index_statement_tokens(&tokens, i)
            {
                let end = statement_end_token(&tokens, i);
                normalize_create_index_statement_tokens(
                    &tokens,
                    i,
                    end,
                    current_index,
                    &mut out,
                    &mut extras,
                );
                i = end;
                continue;
            }
            if token_is_unquoted_word(&token.token, "ALTER")
                && is_alter_table_statement_tokens(&tokens, i)
            {
                let end = statement_end_token(&tokens, i);
                normalize_alter_table_statement_tokens(
                    sql,
                    &tokens,
                    i,
                    end,
                    current_index,
                    &mut out,
                    &mut extras,
                );
                if extras.error.is_some() {
                    return (out, extras);
                }
                i = end;
                continue;
            }
        }
        out.push(token.clone());
        i += 1;
    }
    (out, extras)
}

/// Name token for a `PREPARE <name> FROM …` statement: identifiers keep their
/// original spelling (including backticks); quoted string names become
/// backtick-quoted identifiers.
fn prepare_name_token(tokens: &[TokenWithSpan], index: usize) -> Option<TokenWithSpan> {
    let token = tokens.get(index)?;
    match &token.token {
        Token::Word(_) => Some(token.clone()),
        Token::SingleQuotedString(value) | Token::DoubleQuotedString(value)
            if !value.is_empty() =>
        {
            Some(TokenWithSpan {
                token: Token::make_word(value, Some('`')),
                span: token.span,
            })
        }
        _ => None,
    }
}

/// Value of `PREPARE <name> FROM <value>`: a string literal (unescaped by the
/// tokenizer), a user variable (`@name[.part…]`) or a bare word. Returns the
/// value text and the token index right after it.
fn prepare_from_value_tokens(
    sql: &str,
    tokens: &[TokenWithSpan],
    start: usize,
) -> Option<(String, usize)> {
    let token = tokens.get(start)?;
    match &token.token {
        Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => {
            Some((value.clone(), start + 1))
        }
        Token::Word(word)
            if word.quote_style.is_none()
                && word.value.starts_with('@')
                && !word.value.starts_with("@@") =>
        {
            let mut end = start + 1;
            while matches!(tokens.get(end).map(|t| &t.token), Some(Token::Period)) {
                let continues = match tokens.get(end + 1).map(|t| &t.token) {
                    Some(Token::Word(word)) => word.quote_style.is_none(),
                    _ => false,
                };
                if !continues {
                    break;
                }
                end += 2;
            }
            let value = token_range_source_text(sql, tokens, start, end)?;
            Some((value, end))
        }
        Token::Word(word) if word.quote_style.is_none() => {
            let value = token_range_source_text(sql, tokens, start, start + 1)?;
            Some((value, start + 1))
        }
        _ => None,
    }
}

/// Rewrite `PREPARE <name> FROM <value>` to `PREPARE <name> AS SELECT 1` on the
/// token stream, recording one slot per statement-initial PREPARE statement:
/// the original value for `FROM`, or `None` for the normal `AS <statement>`
/// form. Rewriting on tokens keeps SQL held inside the value string untouched
/// by the remaining bridge passes.
fn normalize_prepare_from_tokens(
    sql: &str,
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, Vec<Option<String>>) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut prepares: Vec<Option<String>> = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            out.push(token.clone());
            at_statement_start = true;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            if token_is_unquoted_word(&token.token, "PREPARE") {
                let name_idx = next_non_trivia_token(&tokens, i + 1);
                let from_idx = next_non_trivia_token(&tokens, name_idx + 1);
                if name_idx < tokens.len()
                    && tokens
                        .get(from_idx)
                        .is_some_and(|t| token_is_unquoted_word(&t.token, "FROM"))
                    && let Some(name_token) = prepare_name_token(&tokens, name_idx)
                {
                    let value_idx = next_non_trivia_token(&tokens, from_idx + 1);
                    if let Some((value, end)) = prepare_from_value_tokens(sql, &tokens, value_idx) {
                        let span = tokens[i].span;
                        out.extend(tokens[i..name_idx].iter().cloned());
                        out.push(name_token);
                        out.push(space_token(span));
                        out.push(replacement_word("AS", &tokens[from_idx]));
                        out.push(space_token(span));
                        out.push(replacement_word("SELECT", &tokens[from_idx]));
                        out.push(space_token(span));
                        out.push(TokenWithSpan {
                            token: Token::Number("1".to_string(), false),
                            span,
                        });
                        prepares.push(Some(value));
                        i = end;
                        continue;
                    }
                }
                prepares.push(None);
            }
        }
        out.push(token.clone());
        i += 1;
    }
    (out, prepares)
}

/// Per-statement binding DDL extras carried from the token-level binding
/// rewrite to lowering (sqlparser rejects TiDB `CREATE/DROP/SET BINDING`).
pub(crate) enum BindingDdlExtra {
    Create {
        original_sql: String,
        bind_sql: String,
        global: bool,
        plan_digest: Option<String>,
    },
    Set {
        original_sql: String,
        enabled: bool,
    },
    Drop {
        original_sql: String,
        sql_digest: Option<String>,
        global: bool,
    },
}

fn binding_word_is(tokens: &[TokenWithSpan], index: usize, expected: &str) -> bool {
    tokens
        .get(index)
        .is_some_and(|token| token_is_unquoted_word(&token.token, expected))
}

fn binding_string_token(tokens: &[TokenWithSpan], index: usize) -> Option<String> {
    tokens
        .get(index)
        .and_then(|token| string_token_value(&token.token))
}

/// Parse a `CREATE [GLOBAL|SESSION] BINDING` body starting at
/// `after_binding`. Returns the consumed token count (within `slice`) and the
/// structured statement fields.
fn parse_create_binding_tokens(
    sql: &str,
    slice: &[TokenWithSpan],
    after_binding: usize,
    global: bool,
) -> Result<(usize, BindingDdlExtra), Error> {
    let pos = next_non_trivia_token(slice, after_binding);
    if binding_word_is(slice, pos, "FROM") {
        // `CREATE … BINDING FROM HISTORY USING PLAN DIGEST '<digest>'`.
        let history = next_non_trivia_token(slice, pos + 1);
        if !binding_word_is(slice, history, "HISTORY") {
            return Err(Error::unsupported("CREATE BINDING FROM without HISTORY"));
        }
        let using = next_non_trivia_token(slice, history + 1);
        if !binding_word_is(slice, using, "USING") {
            return Err(Error::unsupported(
                "CREATE BINDING FROM HISTORY without USING",
            ));
        }
        let plan = next_non_trivia_token(slice, using + 1);
        if !binding_word_is(slice, plan, "PLAN") {
            return Err(Error::unsupported(
                "CREATE BINDING FROM HISTORY without PLAN",
            ));
        }
        let digest_kw = next_non_trivia_token(slice, plan + 1);
        if !binding_word_is(slice, digest_kw, "DIGEST") {
            return Err(Error::unsupported(
                "CREATE BINDING FROM HISTORY without DIGEST",
            ));
        }
        let digest_idx = next_non_trivia_token(slice, digest_kw + 1);
        let digest = binding_string_token(slice, digest_idx)
            .ok_or_else(|| Error::unsupported("CREATE BINDING FROM HISTORY digest"))?;
        return Ok((
            digest_idx + 1,
            BindingDdlExtra::Create {
                original_sql: String::new(),
                bind_sql: String::new(),
                global,
                plan_digest: Some(digest),
            },
        ));
    }
    if !binding_word_is(slice, pos, "FOR") {
        return Err(Error::unsupported("CREATE BINDING without FOR"));
    }
    let after_for = next_non_trivia_token(slice, pos + 1);
    let using_idx = (after_for..slice.len())
        .find(|&idx| token_is_unquoted_word(&slice[idx].token, "USING"))
        .ok_or_else(|| Error::unsupported("CREATE BINDING without USING"))?;
    let original_sql =
        token_range_source_text(sql, slice, after_for, using_idx).unwrap_or_default();
    let bind_start = next_non_trivia_token(slice, using_idx + 1);
    let bind_sql = token_range_source_text(sql, slice, bind_start, slice.len()).unwrap_or_default();
    if original_sql.is_empty() || bind_sql.is_empty() {
        return Err(Error::unsupported("CREATE BINDING with empty SQL"));
    }
    Ok((
        slice.len(),
        BindingDdlExtra::Create {
            original_sql,
            bind_sql,
            global,
            plan_digest: None,
        },
    ))
}

/// Parse a `DROP [GLOBAL|SESSION] BINDING` body starting after `BINDING`.
fn parse_drop_binding_tokens(
    sql: &str,
    slice: &[TokenWithSpan],
    after_binding: usize,
    global: bool,
) -> Result<(usize, BindingDdlExtra), Error> {
    let mut pos = next_non_trivia_token(slice, after_binding);
    if binding_word_is(slice, pos, "FOR") {
        pos = next_non_trivia_token(slice, pos + 1);
    }
    if binding_word_is(slice, pos, "SQL") {
        // `DROP … BINDING FOR SQL DIGEST '<digest>'`.
        let digest_kw = next_non_trivia_token(slice, pos + 1);
        if !binding_word_is(slice, digest_kw, "DIGEST") {
            return Err(Error::unsupported("DROP BINDING FOR SQL without DIGEST"));
        }
        let digest_idx = next_non_trivia_token(slice, digest_kw + 1);
        let digest = binding_string_token(slice, digest_idx)
            .ok_or_else(|| Error::unsupported("DROP BINDING digest"))?;
        return Ok((
            digest_idx + 1,
            BindingDdlExtra::Drop {
                original_sql: String::new(),
                sql_digest: Some(digest),
                global,
            },
        ));
    }
    // `DROP … BINDING FOR <sql> [USING <sql>]`: the optional USING clause only
    // narrows the match by bind SQL, so keep the original SQL and drop the rest.
    let using_idx =
        (pos..slice.len()).find(|&idx| token_is_unquoted_word(&slice[idx].token, "USING"));
    let original_end = using_idx.unwrap_or(slice.len());
    let original_sql = token_range_source_text(sql, slice, pos, original_end).unwrap_or_default();
    if original_sql.is_empty() {
        return Err(Error::unsupported("DROP BINDING with empty SQL"));
    }
    Ok((
        slice.len(),
        BindingDdlExtra::Drop {
            original_sql,
            sql_digest: None,
            global,
        },
    ))
}

/// Rewrite statement-initial TiDB `CREATE/DROP/SET BINDING` statements to
/// plain `SHOW TABLES` stubs on a tokenized view of `sql` before the remaining
/// text-level bridge passes run (so binding SQL is not scanned by those
/// passes). Returns `(statement ordinal, extra)` for each rewritten statement.
pub(crate) fn rewrite_binding_ddl(
    sql: &str,
) -> Result<(String, Vec<(usize, BindingDdlExtra)>), Error> {
    if !sql
        .as_bytes()
        .windows("binding".len())
        .any(|window| window.eq_ignore_ascii_case(b"binding"))
    {
        return Ok((sql.to_string(), Vec::new()));
    }
    let dialect = TiDBDialect::new();
    let Ok(tokens) = Tokenizer::new(&dialect, sql)
        .with_unescape(true)
        .tokenize_with_location()
    else {
        return Ok((sql.to_string(), Vec::new()));
    };
    let mut replacements: Vec<(usize, usize)> = Vec::new();
    let mut extras: Vec<(usize, BindingDdlExtra)> = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut stmt_index = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            let current_index = stmt_index;
            stmt_index += 1;
            let end = tokens[i..]
                .iter()
                .position(|t| matches!(t.token, Token::SemiColon))
                .map_or(tokens.len(), |rel| i + rel);
            let slice = &tokens[i..end];
            let parsed = if binding_word_is(slice, 0, "CREATE") {
                let mut global = false;
                let mut after_scope = next_non_trivia_token(slice, 1);
                if binding_word_is(slice, after_scope, "GLOBAL")
                    || binding_word_is(slice, after_scope, "SESSION")
                {
                    global = binding_word_is(slice, after_scope, "GLOBAL");
                    after_scope = next_non_trivia_token(slice, after_scope + 1);
                }
                if binding_word_is(slice, after_scope, "BINDING") {
                    let after_binding = next_non_trivia_token(slice, after_scope + 1);
                    Some(parse_create_binding_tokens(
                        sql,
                        slice,
                        after_binding,
                        global,
                    )?)
                } else {
                    None
                }
            } else if binding_word_is(slice, 0, "DROP") {
                let mut global = false;
                let mut after_scope = next_non_trivia_token(slice, 1);
                if binding_word_is(slice, after_scope, "GLOBAL")
                    || binding_word_is(slice, after_scope, "SESSION")
                {
                    global = binding_word_is(slice, after_scope, "GLOBAL");
                    after_scope = next_non_trivia_token(slice, after_scope + 1);
                }
                if binding_word_is(slice, after_scope, "BINDING") {
                    let after_binding = next_non_trivia_token(slice, after_scope + 1);
                    Some(parse_drop_binding_tokens(
                        sql,
                        slice,
                        after_binding,
                        global,
                    )?)
                } else {
                    None
                }
            } else if binding_word_is(slice, 0, "SET") {
                let binding = next_non_trivia_token(slice, 1);
                if binding_word_is(slice, binding, "BINDING") {
                    let qualified = next_non_trivia_token(slice, binding + 1);
                    let enabled = if binding_word_is(slice, qualified, "DISABLED") {
                        Some(false)
                    } else if binding_word_is(slice, qualified, "ENABLED") {
                        Some(true)
                    } else {
                        None
                    };
                    if let Some(enabled) = enabled {
                        let after_kw = next_non_trivia_token(slice, qualified + 1);
                        if binding_word_is(slice, after_kw, "FOR") {
                            let original_start = next_non_trivia_token(slice, after_kw + 1);
                            let original_sql =
                                token_range_source_text(sql, slice, original_start, slice.len())
                                    .unwrap_or_default();
                            Some((
                                slice.len(),
                                BindingDdlExtra::Set {
                                    original_sql,
                                    enabled,
                                },
                            ))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
            if let Some((consumed, extra)) = parsed
                && let (Some(start_offset), Some(end_offset)) = (
                    location_byte_offset(sql, token.span.start),
                    tokens
                        .get(i + consumed.saturating_sub(1))
                        .and_then(|last| location_byte_offset(sql, last.span.end)),
                )
            {
                replacements.push((start_offset, end_offset));
                extras.push((current_index, extra));
                i += consumed;
                continue;
            }
        }
        i += 1;
    }
    if replacements.is_empty() {
        return Ok((sql.to_string(), extras));
    }
    let mut out = String::with_capacity(sql.len());
    let mut last = 0usize;
    for (start, end) in replacements {
        if start < last || end > sql.len() {
            continue;
        }
        out.push_str(&sql[last..start]);
        out.push_str("SHOW TABLES");
        last = end;
    }
    out.push_str(&sql[last..]);
    Ok((out, extras))
}

/// TLS cipher names TiDB accepts in `REQUIRE CIPHER '…'`
/// (`pkg/util/collate` / `sql/auth` keep the same list).
pub(crate) const SUPPORTED_CIPHERS: &[&str] = &[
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
pub(crate) fn valid_x509_name(name: &str) -> bool {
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

/// One `GRANT` statement's `(IDENTIFIED BY, REQUIRE, WITH GRANT OPTION)`
/// suffix; `None` when the statement carries no suffix.
pub(crate) type GrantAuthSuffix = Option<(Option<String>, Option<RequireClause>, bool)>;

fn unexpected_grant_suffix_error(sql: &str, token: &TokenWithSpan) -> Error {
    let bytes = sql.as_bytes();
    let start = location_byte_offset(sql, token.span.start)
        .unwrap_or(0)
        .min(bytes.len());
    let token_len = bytes[start..]
        .iter()
        .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_')
        .count()
        .max(1);
    let col_index = (start + token_len - 1).min(bytes.len());
    let near = String::from_utf8_lossy(&bytes[start..]);
    let near = near.trim_end();
    let line = bytes[..col_index].iter().filter(|b| **b == b'\n').count() + 1;
    let line_start = bytes[..col_index]
        .iter()
        .rposition(|b| *b == b'\n')
        .unwrap_or(0);
    let col = col_index - line_start + 1;
    Error::new(
        ERR_PARSE_ERROR,
        format!(
            "You have an error in your SQL syntax; check the manual that corresponds to your TiDB version for the right syntax to use line {line} column {col} near \"{near}\" "
        ),
    )
}

/// Value token after `IDENTIFIED BY` / `REQUIRE ISSUER|SUBJECT|CIPHER`: a
/// quoted literal (already unescaped by the tokenizer) or an identifier.
fn grant_quoted_or_ident_token(token: &Token) -> Option<String> {
    match token {
        Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => Some(value.clone()),
        Token::Word(word) => Some(word.value.clone()),
        Token::Number(value, _) => Some(value.clone()),
        _ => None,
    }
}

fn parse_require_clause_tokens(
    slice: &[TokenWithSpan],
    start: usize,
) -> Result<(RequireClause, usize), Error> {
    let mut clause = RequireClause::default();
    let mut i = start;
    loop {
        i = next_non_trivia_token(slice, i);
        if i >= slice.len() {
            break;
        }
        if binding_word_is(slice, i, "NONE") {
            if clause.none {
                break;
            }
            clause.none = true;
            i += 1;
            continue;
        }
        if binding_word_is(slice, i, "SSL") {
            if clause.ssl {
                break;
            }
            clause.ssl = true;
            i += 1;
            continue;
        }
        if binding_word_is(slice, i, "X509") {
            if clause.x509 {
                break;
            }
            clause.x509 = true;
            i += 1;
            continue;
        }
        if binding_word_is(slice, i, "AND") {
            i += 1;
            continue;
        }
        let name = if binding_word_is(slice, i, "ISSUER") {
            Some("ISSUER")
        } else if binding_word_is(slice, i, "SUBJECT") {
            Some("SUBJECT")
        } else if binding_word_is(slice, i, "CIPHER") {
            Some("CIPHER")
        } else {
            None
        };
        let Some(name) = name else {
            break;
        };
        if match name {
            "ISSUER" => clause.issuer.is_some(),
            "SUBJECT" => clause.subject.is_some(),
            _ => clause.cipher.is_some(),
        } {
            return Err(Error::new(
                sealdb_errno::ERR_UNKNOWN_ERROR,
                format!("Duplicate require {name} clause"),
            ));
        }
        let value_idx = next_non_trivia_token(slice, i + 1);
        let (after, value) = match slice
            .get(value_idx)
            .and_then(|token| grant_quoted_or_ident_token(&token.token))
        {
            Some(value) => (value_idx + 1, value),
            None => (value_idx, String::new()),
        };
        match name {
            "ISSUER" => clause.issuer = Some(value),
            "SUBJECT" => clause.subject = Some(value),
            _ => clause.cipher = Some(value),
        }
        i = next_non_trivia_token(slice, after);
    }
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

fn parse_grant_auth_suffix_tokens(
    sql: &str,
    slice: &[TokenWithSpan],
) -> Result<(Option<String>, Option<RequireClause>, bool), Error> {
    let mut i = 0usize;
    let mut auth = None;
    let mut require = None;
    loop {
        i = next_non_trivia_token(slice, i);
        if i >= slice.len() {
            break;
        }
        if binding_word_is(slice, i, "IDENTIFIED") {
            let by_idx = next_non_trivia_token(slice, i + 1);
            if !binding_word_is(slice, by_idx, "BY") {
                return Err(Error::unsupported("IDENTIFIED without BY"));
            }
            let mut value_idx = next_non_trivia_token(slice, by_idx + 1);
            if binding_word_is(slice, value_idx, "PASSWORD") {
                value_idx = next_non_trivia_token(slice, value_idx + 1);
            }
            match slice
                .get(value_idx)
                .and_then(|token| grant_quoted_or_ident_token(&token.token))
            {
                Some(value) => {
                    auth = Some(value);
                    i = value_idx + 1;
                }
                None => {
                    auth = Some(String::new());
                    i = value_idx;
                }
            }
            continue;
        }
        if binding_word_is(slice, i, "REQUIRE") {
            let (clause, after) = parse_require_clause_tokens(slice, i + 1)?;
            require = Some(clause);
            i = next_non_trivia_token(slice, after);
            continue;
        }
        break;
    }
    let mut with_grant = false;
    if binding_word_is(slice, i, "WITH") {
        let grant_idx = next_non_trivia_token(slice, i + 1);
        if binding_word_is(slice, grant_idx, "GRANT") {
            let option_idx = next_non_trivia_token(slice, grant_idx + 1);
            if binding_word_is(slice, option_idx, "OPTION") {
                with_grant = true;
                i = next_non_trivia_token(slice, option_idx + 1);
            }
        }
    }
    let leftover = next_non_trivia_token(slice, i);
    if let Some(token) = slice.get(leftover) {
        return Err(unexpected_grant_suffix_error(sql, token));
    }
    Ok((auth, require, with_grant))
}

/// `GRANT … ON … [IDENTIFIED BY 'pwd' | REQUIRE …] [WITH GRANT OPTION]`
/// suffix that sqlparser's GRANT grammar does not take. Rewrites each
/// privilege grant to its plain form (re-adding `WITH GRANT OPTION`) and
/// returns one entry per privilege grant statement, aligned with the lowered
/// `Statement::Grant`s (`None` when the statement has no extension suffix).
pub(crate) fn rewrite_grant_auth_suffix(
    sql: &str,
) -> Result<(String, Vec<GrantAuthSuffix>), Error> {
    if !sql
        .as_bytes()
        .windows("grant".len())
        .any(|window| window.eq_ignore_ascii_case(b"grant"))
    {
        return Ok((sql.to_string(), Vec::new()));
    }
    let dialect = TiDBDialect::new();
    let Ok(tokens) = Tokenizer::new(&dialect, sql)
        .with_unescape(true)
        .tokenize_with_location()
    else {
        return Ok((sql.to_string(), Vec::new()));
    };
    let mut replacements: Vec<(usize, usize, String)> = Vec::new();
    let mut extras: Vec<GrantAuthSuffix> = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            if token_is_unquoted_word(&token.token, "GRANT") {
                let end = tokens[i..]
                    .iter()
                    .position(|t| matches!(t.token, Token::SemiColon))
                    .map_or(tokens.len(), |rel| i + rel);
                let slice = &tokens[i..end];
                let mut has_on = false;
                let mut after_to = false;
                let mut suffix = None;
                for (idx, tok) in slice.iter().enumerate().skip(1) {
                    if matches!(tok.token, Token::Whitespace(_)) {
                        continue;
                    }
                    if token_is_unquoted_word(&tok.token, "ON") {
                        has_on = true;
                    } else if token_is_unquoted_word(&tok.token, "TO") {
                        after_to = true;
                    } else if after_to
                        && (token_is_unquoted_word(&tok.token, "IDENTIFIED")
                            || token_is_unquoted_word(&tok.token, "REQUIRE"))
                    {
                        suffix = Some(idx);
                        break;
                    }
                }
                if has_on {
                    match suffix {
                        Some(suffix_idx) => {
                            let (auth, require, with_grant) =
                                parse_grant_auth_suffix_tokens(sql, &slice[suffix_idx..])?;
                            let suffix_start =
                                location_byte_offset(sql, slice[suffix_idx].span.start)
                                    .unwrap_or(0);
                            let bytes = sql.as_bytes();
                            let mut start_offset = suffix_start.min(bytes.len());
                            while start_offset > 0 && bytes[start_offset - 1].is_ascii_whitespace()
                            {
                                start_offset -= 1;
                            }
                            let end_offset = tokens
                                .get(end)
                                .and_then(|semi| location_byte_offset(sql, semi.span.start))
                                .or(Some(sql.len()));
                            if let Some(end_offset) = end_offset {
                                let replacement = if with_grant {
                                    " WITH GRANT OPTION".to_string()
                                } else {
                                    String::new()
                                };
                                replacements.push((start_offset, end_offset, replacement));
                            }
                            extras.push(Some((auth, require, with_grant)));
                        }
                        None => extras.push(None),
                    }
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    if replacements.is_empty() {
        return Ok((sql.to_string(), extras));
    }
    let mut out = String::with_capacity(sql.len());
    let mut last = 0usize;
    for (start, end, replacement) in replacements {
        if start < last || end > sql.len() || start > end {
            continue;
        }
        out.push_str(&sql[last..start]);
        out.push_str(&replacement);
        last = end;
    }
    out.push_str(&sql[last..]);
    Ok((out, extras))
}

fn sql_contains_ignore_case(sql: &str, needle: &str) -> bool {
    let needle = needle.as_bytes();
    !needle.is_empty()
        && sql
            .as_bytes()
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

fn missing_grant_user_error() -> Error {
    Error::new(ERR_PARSE_ERROR, "missing user")
}

/// One quoted or unquoted account-name token: `(value, was_quoted, next)`.
fn grant_identity_value_token(
    tokens: &[TokenWithSpan],
    index: usize,
) -> Option<(String, bool, usize)> {
    match &tokens.get(index)?.token {
        Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => {
            Some((value.clone(), true, index + 1))
        }
        Token::Word(word) => Some((word.value.clone(), word.quote_style.is_some(), index + 1)),
        Token::Number(value, _)
            if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) =>
        {
            Some((value.clone(), false, index + 1))
        }
        _ => None,
    }
}

/// Read the host after `@` was consumed. `from` is the token index after the
/// `@` (or after a user token whose value ended with `@`, as the tokenizer
/// keeps `web@'%'` as `Word("web@")` + `'%'`).
fn parse_grant_host_tokens(tokens: &[TokenWithSpan], from: usize) -> (String, usize) {
    let idx = next_non_trivia_token(tokens, from);
    if let Some(Token::Word(word)) = tokens.get(idx).map(|token| &token.token)
        && word.quote_style.is_none()
        && word.value.starts_with('@')
    {
        let remainder = &word.value[1..];
        if remainder.is_empty() {
            let next = next_non_trivia_token(tokens, idx + 1);
            if let Some((host, _, after)) = grant_identity_value_token(tokens, next) {
                return (host, after);
            }
            return (String::new(), next);
        }
        let host = remainder.split('@').next().unwrap_or("").to_string();
        return (host, idx + 1);
    }
    let Some((host, _, after)) = grant_identity_value_token(tokens, idx) else {
        return (String::new(), idx);
    };
    if let Some(Token::Word(word)) = tokens.get(idx).map(|token| &token.token)
        && word.quote_style.is_none()
    {
        let host = host.split('@').next().unwrap_or("").to_string();
        return (host, after);
    }
    (host, after)
}

/// Read a `user[@host]` identity from the token stream. The host defaults to
/// `%`. Mirrors MySQL's byte-level reading where `@` is not an identifier
/// character, including the tokenizer's unquoted `user@host` quirks.
fn parse_grant_user_identity_tokens(
    tokens: &[TokenWithSpan],
    start: usize,
) -> Result<Option<(UserIdentity, usize)>, Error> {
    let i = next_non_trivia_token(tokens, start);
    if i >= tokens.len() {
        return Ok(None);
    }
    if binding_word_is(tokens, i, "CURRENT_USER") {
        let mut end = i + 1;
        let open = next_non_trivia_token(tokens, end);
        if matches!(tokens.get(open).map(|t| &t.token), Some(Token::LParen)) {
            let close = next_non_trivia_token(tokens, open + 1);
            if matches!(tokens.get(close).map(|t| &t.token), Some(Token::RParen)) {
                end = close + 1;
            }
        }
        return Ok(Some((UserIdentity::new("", ""), end)));
    }
    if binding_word_is(tokens, i, "USER") {
        let open = next_non_trivia_token(tokens, i + 1);
        if matches!(tokens.get(open).map(|t| &t.token), Some(Token::LParen)) {
            let close = next_non_trivia_token(tokens, open + 1);
            if matches!(tokens.get(close).map(|t| &t.token), Some(Token::RParen)) {
                return Ok(Some((UserIdentity::new("", ""), close + 1)));
            }
        }
    }
    if let Some(Token::Word(word)) = tokens.get(i).map(|t| &t.token)
        && word.quote_style.is_none()
        && let Some(at) = word.value.find('@')
    {
        let user = &word.value[..at];
        if user.is_empty() {
            return Err(missing_grant_user_error());
        }
        let remainder = &word.value[at + 1..];
        if remainder.is_empty() {
            let (host, end) = parse_grant_host_tokens(tokens, i + 1);
            return Ok(Some((UserIdentity::new(user.to_string(), host), end)));
        }
        let host = remainder.to_string();
        return Ok(Some((UserIdentity::new(user.to_string(), host), i + 1)));
    }
    let Some((user, quoted, after_user)) = grant_identity_value_token(tokens, i) else {
        return Err(missing_grant_user_error());
    };
    if user.is_empty() && !quoted {
        return Err(missing_grant_user_error());
    }
    let next = next_non_trivia_token(tokens, after_user);
    if matches!(tokens.get(next).map(|t| &t.token), Some(Token::AtSign)) {
        let (host, end) = parse_grant_host_tokens(tokens, next + 1);
        return Ok(Some((UserIdentity::new(user, host), end)));
    }
    if let Some(Token::Word(word)) = tokens.get(next).map(|t| &t.token)
        && word.quote_style.is_none()
        && word.value.starts_with('@')
    {
        let (host, end) = parse_grant_host_tokens(tokens, next);
        return Ok(Some((UserIdentity::new(user, host), end)));
    }
    Ok(Some((UserIdentity::new(user, "%"), after_user)))
}

fn parse_grant_user_list_tokens(
    tokens: &[TokenWithSpan],
    start: usize,
) -> Result<(Vec<UserIdentity>, usize), Error> {
    let mut users = Vec::new();
    let mut i = next_non_trivia_token(tokens, start);
    loop {
        if i >= tokens.len() || matches!(tokens[i].token, Token::SemiColon) {
            break;
        }
        match parse_grant_user_identity_tokens(tokens, i)? {
            Some((user, next)) => {
                users.push(user);
                i = next_non_trivia_token(tokens, next);
            }
            None => break,
        }
        if matches!(tokens.get(i).map(|t| &t.token), Some(Token::Comma)) {
            i = next_non_trivia_token(tokens, i + 1);
            continue;
        }
        break;
    }
    Ok((users, i))
}

/// Source text covered by a token range with leading/trailing trivia trimmed.
fn token_slice_source_text(
    sql: &str,
    tokens: &[TokenWithSpan],
    start: usize,
    end: usize,
) -> Option<String> {
    let mut first = start;
    while first < end
        && matches!(
            tokens.get(first).map(|t| &t.token),
            Some(Token::Whitespace(_))
        )
    {
        first += 1;
    }
    let mut last = end;
    while last > first
        && matches!(
            tokens.get(last - 1).map(|t| &t.token),
            Some(Token::Whitespace(_))
        )
    {
        last -= 1;
    }
    if first >= last {
        return None;
    }
    let start_offset = location_byte_offset(sql, tokens[first].span.start)?;
    let end_offset = location_byte_offset(sql, tokens[last - 1].span.end)?;
    if start_offset >= end_offset {
        return None;
    }
    let text = sql.get(start_offset..end_offset)?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Split one `role[@host]` segment (as isolated source text) at the first `@`
/// outside quotes and strip one layer of matching quotes.
fn parse_role_identity_text(text: &str) -> Option<UserIdentity> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let mut quote: Option<char> = None;
    let mut at: Option<usize> = None;
    for (idx, ch) in text.char_indices() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == '\'' || ch == '"' || ch == '`' => quote = Some(ch),
            None if ch == '@' => {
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
        Some(idx) => Some(UserIdentity::new(
            unquote(&text[..idx]),
            unquote(&text[idx + 1..]),
        )),
        None => Some(UserIdentity::new(unquote(text), "%")),
    }
}

fn parse_role_list_tokens(
    sql: &str,
    tokens: &[TokenWithSpan],
    start: usize,
    end: usize,
) -> Vec<UserIdentity> {
    let mut roles = Vec::new();
    let mut segment_start = start;
    let mut i = start;
    loop {
        let separator = i == end
            || matches!(
                tokens.get(i).map(|t| &t.token),
                Some(Token::Comma) | Some(Token::SemiColon)
            );
        if separator {
            if let Some(text) = token_slice_source_text(sql, tokens, segment_start, i)
                && let Some(role) = parse_role_identity_text(&text)
            {
                roles.push(role);
            }
            segment_start = i + 1;
        }
        if i >= end {
            break;
        }
        i += 1;
    }
    roles
}

/// Static privilege keywords, longest first so `CREATE TEMPORARY TABLES` wins
/// over `CREATE`.
const STATIC_PRIVILEGES: [(&str, PrivilegeType); 31] = [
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

fn static_priv_at_tokens(tokens: &[TokenWithSpan], start: usize) -> Option<(PrivilegeType, usize)> {
    for (keywords, tp) in STATIC_PRIVILEGES {
        let mut pos = next_non_trivia_token(tokens, start);
        let mut matched = true;
        for word in keywords.split(' ') {
            if !binding_word_is(tokens, pos, word) {
                matched = false;
                break;
            }
            pos = next_non_trivia_token(tokens, pos + 1);
        }
        if matched {
            return Some((tp, pos));
        }
    }
    None
}

/// Names that terminate a dynamic-privilege list: `ALL`, `USAGE`,
/// `GRANT OPTION`, and every static privilege (`SELECT`, `SHOW VIEW`, …).
fn is_static_or_reserved_priv_tokens(tokens: &[TokenWithSpan], index: usize) -> bool {
    if binding_word_is(tokens, index, "ALL") || binding_word_is(tokens, index, "USAGE") {
        return true;
    }
    if binding_word_is(tokens, index, "GRANT") {
        let next = next_non_trivia_token(tokens, index + 1);
        if binding_word_is(tokens, next, "OPTION") || binding_word_is(tokens, next, "TO") {
            return true;
        }
    }
    static_priv_at_tokens(tokens, index).is_some()
}

fn parse_dynamic_priv_list_tokens(tokens: &[TokenWithSpan], start: usize) -> (Vec<String>, usize) {
    let mut privs = Vec::new();
    let mut i = next_non_trivia_token(tokens, start);
    while let Some((name, _, next)) = grant_identity_value_token(tokens, i) {
        if name.is_empty() || is_static_or_reserved_priv_tokens(tokens, i) {
            break;
        }
        privs.push(name.to_ascii_uppercase());
        i = next_non_trivia_token(tokens, next);
        // Only consume the comma when another dynamic privilege follows;
        // otherwise leave it for the mixed static/dynamic caller.
        if matches!(tokens.get(i).map(|t| &t.token), Some(Token::Comma)) {
            let after_comma = next_non_trivia_token(tokens, i + 1);
            let peek = grant_identity_value_token(tokens, after_comma);
            if peek.is_some_and(|(peek, _, _)| {
                !peek.is_empty() && !is_static_or_reserved_priv_tokens(tokens, after_comma)
            }) {
                i = after_comma;
                continue;
            }
        }
        break;
    }
    (privs, i)
}

fn parse_priv_columns_tokens(tokens: &[TokenWithSpan], open: usize) -> (Vec<String>, usize) {
    let mut cols = Vec::new();
    let mut i = open + 1;
    loop {
        i = next_non_trivia_token(tokens, i);
        let Some((name, _, next)) = grant_identity_value_token(tokens, i) else {
            return (cols, i);
        };
        if name.is_empty() {
            return (cols, i);
        }
        cols.push(name);
        i = next_non_trivia_token(tokens, next);
        if matches!(tokens.get(i).map(|t| &t.token), Some(Token::Comma)) {
            i = next_non_trivia_token(tokens, i + 1);
            continue;
        }
        if matches!(tokens.get(i).map(|t| &t.token), Some(Token::RParen)) {
            i += 1;
        }
        break;
    }
    (cols, i)
}

fn parse_table_priv_level_tokens(
    tokens: &[TokenWithSpan],
    start: usize,
) -> Option<(GrantLevel, usize)> {
    let i = next_non_trivia_token(tokens, start);
    if matches!(tokens.get(i).map(|t| &t.token), Some(Token::Mul)) {
        let j = next_non_trivia_token(tokens, i + 1);
        if !matches!(tokens.get(j).map(|t| &t.token), Some(Token::Period)) {
            // `GRANT … ON *` targets every table in the session database.
            return Some((
                GrantLevel {
                    level: GrantLevelType::DB,
                    db_name: String::new(),
                    table_name: String::new(),
                },
                j,
            ));
        }
        let j = next_non_trivia_token(tokens, j + 1);
        if !matches!(tokens.get(j).map(|t| &t.token), Some(Token::Mul)) {
            return None;
        }
        return Some((
            GrantLevel {
                level: GrantLevelType::Global,
                db_name: String::new(),
                table_name: String::new(),
            },
            next_non_trivia_token(tokens, j + 1),
        ));
    }
    let (first, _, after_first) = grant_identity_value_token(tokens, i)?;
    if first.is_empty() {
        return None;
    }
    let j = next_non_trivia_token(tokens, after_first);
    if !matches!(tokens.get(j).map(|t| &t.token), Some(Token::Period)) {
        return Some((
            GrantLevel {
                level: GrantLevelType::Table,
                db_name: String::new(),
                table_name: first,
            },
            j,
        ));
    }
    let k = next_non_trivia_token(tokens, j + 1);
    if matches!(tokens.get(k).map(|t| &t.token), Some(Token::Mul)) {
        return Some((
            GrantLevel {
                level: GrantLevelType::DB,
                db_name: first,
                table_name: String::new(),
            },
            next_non_trivia_token(tokens, k + 1),
        ));
    }
    let (second, _, after_second) = grant_identity_value_token(tokens, k)?;
    if second.is_empty() {
        return None;
    }
    Some((
        GrantLevel {
            level: GrantLevelType::Table,
            db_name: first,
            table_name: second,
        },
        after_second,
    ))
}

fn parse_table_priv_list_tokens(
    tokens: &[TokenWithSpan],
    start: usize,
) -> Option<(Vec<PrivElem>, Vec<String>, usize)> {
    let mut privs = Vec::new();
    let mut dynamic_privs: Vec<String> = Vec::new();
    let mut i = next_non_trivia_token(tokens, start);
    loop {
        // `REVOKE SELECT, GRANT OPTION ON …`: the trailing grant-option clause
        // ends the privilege list (handled by the caller).
        if binding_word_is(tokens, i, "GRANT") {
            let after_grant = next_non_trivia_token(tokens, i + 1);
            if binding_word_is(tokens, after_grant, "OPTION") {
                break;
            }
        }
        let (dyns, next) = parse_dynamic_priv_list_tokens(tokens, i);
        if !dyns.is_empty() {
            dynamic_privs.extend(dyns);
            i = next_non_trivia_token(tokens, next);
            if matches!(tokens.get(i).map(|t| &t.token), Some(Token::Comma)) {
                i = next_non_trivia_token(tokens, i + 1);
                continue;
            }
            break;
        }
        if binding_word_is(tokens, i, "ALL") {
            let mut next = next_non_trivia_token(tokens, i + 1);
            if binding_word_is(tokens, next, "PRIVILEGES") {
                next = next_non_trivia_token(tokens, next + 1);
            }
            if matches!(tokens.get(next).map(|t| &t.token), Some(Token::Comma))
                || binding_word_is(tokens, next, "ON")
            {
                privs.push(PrivElem {
                    tp: PrivilegeType::ALL,
                    cols: Vec::new(),
                });
                i = next;
                if matches!(tokens.get(i).map(|t| &t.token), Some(Token::Comma)) {
                    i = next_non_trivia_token(tokens, i + 1);
                    continue;
                }
                break;
            }
            return None;
        }
        // `USAGE` grants no privilege.
        if binding_word_is(tokens, i, "USAGE") {
            let next = next_non_trivia_token(tokens, i + 1);
            if binding_word_is(tokens, next, "ON") {
                i = next;
                break;
            }
            return None;
        }
        let (tp, next_after_kw) = static_priv_at_tokens(tokens, i)?;
        let mut next = next_non_trivia_token(tokens, next_after_kw);
        let mut cols = Vec::new();
        if matches!(tokens.get(next).map(|t| &t.token), Some(Token::LParen)) {
            let (parsed, after_cols) = parse_priv_columns_tokens(tokens, next);
            cols = parsed;
            next = next_non_trivia_token(tokens, after_cols);
        }
        privs.push(PrivElem { tp, cols });
        i = next;
        if matches!(tokens.get(i).map(|t| &t.token), Some(Token::Comma)) {
            i = next_non_trivia_token(tokens, i + 1);
            continue;
        }
        break;
    }
    Some((privs, dynamic_privs, i))
}

fn parse_with_grant_option_tokens(tokens: &[TokenWithSpan], index: usize) -> Option<usize> {
    let with = next_non_trivia_token(tokens, index);
    if !binding_word_is(tokens, with, "WITH") {
        return None;
    }
    let grant = next_non_trivia_token(tokens, with + 1);
    if !binding_word_is(tokens, grant, "GRANT") {
        return None;
    }
    let option = next_non_trivia_token(tokens, grant + 1);
    if !binding_word_is(tokens, option, "OPTION") {
        return None;
    }
    Some(option + 1)
}

fn parse_set_default_role_tokens(
    sql: &str,
    tokens: &[TokenWithSpan],
) -> Result<Option<(usize, SealdbStatement)>, Error> {
    let mut i = next_non_trivia_token(tokens, 1);
    if !binding_word_is(tokens, i, "DEFAULT") {
        return Ok(None);
    }
    i = next_non_trivia_token(tokens, i + 1);
    if !binding_word_is(tokens, i, "ROLE") {
        return Ok(None);
    }
    i = next_non_trivia_token(tokens, i + 1);
    let kind = if binding_word_is(tokens, i, "NONE") {
        i = next_non_trivia_token(tokens, i + 1);
        SetRoleKind::None
    } else if binding_word_is(tokens, i, "ALL") {
        i = next_non_trivia_token(tokens, i + 1);
        SetRoleKind::All
    } else {
        let roles_start = i;
        let mut depth = 0i32;
        let mut separator = None;
        let mut j = roles_start;
        while j < tokens.len() {
            match &tokens[j].token {
                Token::LParen => depth += 1,
                Token::RParen => depth = depth.saturating_sub(1),
                _ if depth == 0 && token_is_unquoted_word(&tokens[j].token, "TO") => {
                    separator = Some(j);
                    break;
                }
                _ => {}
            }
            j += 1;
        }
        let Some(separator) = separator else {
            return Ok(None);
        };
        let roles = parse_role_list_tokens(sql, tokens, roles_start, separator);
        if roles.is_empty() {
            return Ok(None);
        }
        i = separator;
        SetRoleKind::Roles(roles)
    };
    if !binding_word_is(tokens, i, "TO") {
        return Ok(None);
    }
    i = next_non_trivia_token(tokens, i + 1);
    let (users, end) = parse_grant_user_list_tokens(tokens, i)?;
    if users.is_empty() {
        return Err(Error::unsupported("SET DEFAULT ROLE without users"));
    }
    Ok(Some((
        end,
        SealdbStatement::SetDefaultRole(SetDefaultRoleStmt { kind, users }),
    )))
}

fn try_parse_grant_role_tokens(
    sql: &str,
    tokens: &[TokenWithSpan],
) -> Result<Option<(usize, SealdbStatement)>, Error> {
    let mut saw_on = false;
    let mut separator = None;
    let mut depth = 0i32;
    let mut i = 1usize;
    while i < tokens.len() {
        match &tokens[i].token {
            Token::LParen => depth += 1,
            Token::RParen => depth = depth.saturating_sub(1),
            _ if depth == 0 && token_is_unquoted_word(&tokens[i].token, "ON") => {
                saw_on = true;
                break;
            }
            _ if depth == 0 && token_is_unquoted_word(&tokens[i].token, "TO") => {
                separator = Some(i);
                break;
            }
            _ => {}
        }
        i += 1;
    }
    if saw_on {
        return Ok(None);
    }
    let Some(separator) = separator else {
        return Ok(None);
    };
    let roles = parse_role_list_tokens(sql, tokens, 1, separator);
    let users_start = next_non_trivia_token(tokens, separator + 1);
    let (users, end) = parse_grant_user_list_tokens(tokens, users_start)?;
    if roles.is_empty() || users.is_empty() {
        return Err(Error::unsupported("GRANT ROLE without roles/users"));
    }
    Ok(Some((
        end,
        SealdbStatement::GrantRole(GrantRoleStmt { roles, users }),
    )))
}

fn try_parse_revoke_role_tokens(
    sql: &str,
    tokens: &[TokenWithSpan],
) -> Result<Option<(usize, SealdbStatement)>, Error> {
    let mut saw_on = false;
    let mut separator = None;
    let mut depth = 0i32;
    let mut i = 1usize;
    while i < tokens.len() {
        match &tokens[i].token {
            Token::LParen => depth += 1,
            Token::RParen => depth = depth.saturating_sub(1),
            _ if depth == 0 && token_is_unquoted_word(&tokens[i].token, "ON") => {
                saw_on = true;
                break;
            }
            _ if depth == 0 && token_is_unquoted_word(&tokens[i].token, "FROM") => {
                separator = Some(i);
                break;
            }
            _ => {}
        }
        i += 1;
    }
    if saw_on {
        return Ok(None);
    }
    let Some(separator) = separator else {
        return Ok(None);
    };
    let roles = parse_role_list_tokens(sql, tokens, 1, separator);
    let users_start = next_non_trivia_token(tokens, separator + 1);
    let (users, end) = parse_grant_user_list_tokens(tokens, users_start)?;
    if roles.is_empty() || users.is_empty() {
        return Err(Error::unsupported("REVOKE ROLE without roles/users"));
    }
    Ok(Some((
        end,
        SealdbStatement::RevokeRole(RevokeRoleStmt { roles, users }),
    )))
}

fn try_parse_dynamic_grant_tokens(
    tokens: &[TokenWithSpan],
) -> Result<Option<(usize, SealdbStatement)>, Error> {
    let start = next_non_trivia_token(tokens, 1);
    let (privs, after_privs) = parse_dynamic_priv_list_tokens(tokens, start);
    if privs.is_empty() {
        return Ok(None);
    }
    let mut i = next_non_trivia_token(tokens, after_privs);
    if !binding_word_is(tokens, i, "ON") {
        return Ok(None);
    }
    i = next_non_trivia_token(tokens, i + 1);
    // Dynamic privileges are global (`*.*`).
    if !(matches!(tokens.get(i).map(|t| &t.token), Some(Token::Mul))
        && matches!(tokens.get(i + 1).map(|t| &t.token), Some(Token::Period))
        && matches!(tokens.get(i + 2).map(|t| &t.token), Some(Token::Mul)))
    {
        return Ok(None);
    }
    i = next_non_trivia_token(tokens, i + 3);
    if !binding_word_is(tokens, i, "TO") {
        return Ok(None);
    }
    i = next_non_trivia_token(tokens, i + 1);
    let (users, end) = parse_grant_user_list_tokens(tokens, i)?;
    let (with_grant, end) = match parse_with_grant_option_tokens(tokens, end) {
        Some(after) => (true, after),
        None => (false, end),
    };
    Ok(Some((
        end,
        SealdbStatement::Grant(GrantStmt {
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
    )))
}

fn try_parse_dynamic_revoke_tokens(
    tokens: &[TokenWithSpan],
) -> Result<Option<(usize, SealdbStatement)>, Error> {
    let start = next_non_trivia_token(tokens, 1);
    let (privs, after_privs) = parse_dynamic_priv_list_tokens(tokens, start);
    if privs.is_empty() {
        return Ok(None);
    }
    let mut i = next_non_trivia_token(tokens, after_privs);
    if !binding_word_is(tokens, i, "ON") {
        return Ok(None);
    }
    i = next_non_trivia_token(tokens, i + 1);
    if !(matches!(tokens.get(i).map(|t| &t.token), Some(Token::Mul))
        && matches!(tokens.get(i + 1).map(|t| &t.token), Some(Token::Period))
        && matches!(tokens.get(i + 2).map(|t| &t.token), Some(Token::Mul)))
    {
        return Ok(None);
    }
    i = next_non_trivia_token(tokens, i + 3);
    if !binding_word_is(tokens, i, "FROM") {
        return Ok(None);
    }
    i = next_non_trivia_token(tokens, i + 1);
    let (users, end) = parse_grant_user_list_tokens(tokens, i)?;
    Ok(Some((
        end,
        SealdbStatement::Revoke(RevokeStmt {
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
    )))
}

fn try_parse_table_priv_grant_tokens(
    tokens: &[TokenWithSpan],
) -> Result<Option<(usize, SealdbStatement)>, Error> {
    let start = next_non_trivia_token(tokens, 1);
    // Bare `GRANT USAGE …` grants nothing but is valid MySQL/TiDB.
    let usage_only = binding_word_is(tokens, start, "USAGE");
    let Some((privs, dynamic_privs, after)) = parse_table_priv_list_tokens(tokens, start) else {
        return Ok(None);
    };
    if privs.is_empty() && dynamic_privs.is_empty() && !usage_only {
        return Ok(None);
    }
    let mut i = next_non_trivia_token(tokens, after);
    if !binding_word_is(tokens, i, "ON") {
        return Ok(None);
    }
    i = next_non_trivia_token(tokens, i + 1);
    let Some((level, after)) = parse_table_priv_level_tokens(tokens, i) else {
        return Ok(None);
    };
    i = next_non_trivia_token(tokens, after);
    if !binding_word_is(tokens, i, "TO") {
        return Ok(None);
    }
    i = next_non_trivia_token(tokens, i + 1);
    let (users, end) = parse_grant_user_list_tokens(tokens, i)?;
    let (with_grant, end) = match parse_with_grant_option_tokens(tokens, end) {
        Some(after) => (true, after),
        None => (false, end),
    };
    Ok(Some((
        end,
        SealdbStatement::Grant(GrantStmt {
            privs,
            level,
            users,
            with_grant,
            dynamic_privs,
            auth: None,
            require: None,
        }),
    )))
}

fn try_parse_table_priv_revoke_tokens(
    tokens: &[TokenWithSpan],
) -> Result<Option<(usize, SealdbStatement)>, Error> {
    let mut i = next_non_trivia_token(tokens, 1);
    let mut grant_option = false;
    let mut grant_option_for = false;
    // MySQL `REVOKE GRANT OPTION ON level FROM user` lists no privileges.
    let mut only_grant_option = false;
    if binding_word_is(tokens, i, "GRANT") {
        let after = next_non_trivia_token(tokens, i + 1);
        if binding_word_is(tokens, after, "OPTION") {
            let after_option = next_non_trivia_token(tokens, after + 1);
            if binding_word_is(tokens, after_option, "FOR") {
                grant_option = true;
                grant_option_for = true;
                i = next_non_trivia_token(tokens, after_option + 1);
            } else if binding_word_is(tokens, after_option, "ON") {
                grant_option = true;
                only_grant_option = true;
                i = after_option;
            }
        }
    }
    let (mut privs, dynamic_privs, after) = if only_grant_option {
        (Vec::new(), Vec::new(), i)
    } else {
        let Some((privs, dynamic_privs, after)) = parse_table_priv_list_tokens(tokens, i) else {
            return Ok(None);
        };
        (privs, dynamic_privs, after)
    };
    // `REVOKE GRANT OPTION FOR priv ...` clears only the grant option bit and
    // keeps the named privileges granted.
    if grant_option_for {
        privs.clear();
    }
    i = next_non_trivia_token(tokens, after);
    // `REVOKE priv, GRANT OPTION ON …`: revoke the named privileges *and*
    // their grant option.
    if binding_word_is(tokens, i, "GRANT") {
        let after_grant = next_non_trivia_token(tokens, i + 1);
        if binding_word_is(tokens, after_grant, "OPTION") {
            grant_option = true;
            i = next_non_trivia_token(tokens, after_grant + 1);
        }
    }
    if !binding_word_is(tokens, i, "ON") {
        return Ok(None);
    }
    i = next_non_trivia_token(tokens, i + 1);
    let Some((level, after)) = parse_table_priv_level_tokens(tokens, i) else {
        return Ok(None);
    };
    i = next_non_trivia_token(tokens, after);
    if !binding_word_is(tokens, i, "FROM") {
        return Ok(None);
    }
    i = next_non_trivia_token(tokens, i + 1);
    let (users, end) = parse_grant_user_list_tokens(tokens, i)?;
    Ok(Some((
        end,
        SealdbStatement::Revoke(RevokeStmt {
            privs,
            level,
            users,
            grant_option,
            dynamic_privs,
        }),
    )))
}

/// sqlparser rejects MySQL `GRANT role TO user`, dynamic privileges like
/// `GRANT BACKUP_ADMIN ON *.*`, two-word privileges (`SHOW VIEW`), and
/// `SET DEFAULT ROLE`. Rewrites each matched statement to a plain
/// `SHOW TABLES` stub and returns `(statement ordinal, structured statement)`
/// so lowering re-attaches it.
pub(crate) fn rewrite_role_grants(
    sql: &str,
) -> Result<(String, Vec<(usize, SealdbStatement)>), Error> {
    if !(sql_contains_ignore_case(sql, "grant")
        || sql_contains_ignore_case(sql, "revoke")
        || (sql_contains_ignore_case(sql, "set")
            && sql_contains_ignore_case(sql, "default")
            && sql_contains_ignore_case(sql, "role")))
    {
        return Ok((sql.to_string(), Vec::new()));
    }
    let dialect = TiDBDialect::new();
    let Ok(tokens) = Tokenizer::new(&dialect, sql)
        .with_unescape(true)
        .tokenize_with_location()
    else {
        return Ok((sql.to_string(), Vec::new()));
    };
    let mut replacements: Vec<(usize, usize, String)> = Vec::new();
    let mut extras: Vec<(usize, SealdbStatement)> = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut stmt_index = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            let current_index = stmt_index;
            stmt_index += 1;
            let is_set = token_is_unquoted_word(&token.token, "SET");
            let is_grant = token_is_unquoted_word(&token.token, "GRANT");
            let is_revoke = token_is_unquoted_word(&token.token, "REVOKE");
            if is_set || is_grant || is_revoke {
                let stmt_end = tokens[i..]
                    .iter()
                    .position(|t| matches!(t.token, Token::SemiColon))
                    .map_or(tokens.len(), |rel| i + rel);
                let slice = &tokens[i..stmt_end];
                let parsed = if is_set {
                    parse_set_default_role_tokens(sql, slice)?
                } else if is_grant {
                    match try_parse_grant_role_tokens(sql, slice)? {
                        Some(parsed) => Some(parsed),
                        None => match try_parse_dynamic_grant_tokens(slice)? {
                            Some(parsed) => Some(parsed),
                            None => try_parse_table_priv_grant_tokens(slice)?,
                        },
                    }
                } else {
                    match try_parse_revoke_role_tokens(sql, slice)? {
                        Some(parsed) => Some(parsed),
                        None => match try_parse_dynamic_revoke_tokens(slice)? {
                            Some(parsed) => Some(parsed),
                            None => try_parse_table_priv_revoke_tokens(slice)?,
                        },
                    }
                };
                if let Some((end, stmt)) = parsed {
                    let start_offset = location_byte_offset(sql, token.span.start).unwrap_or(0);
                    let end_offset = if end < slice.len() {
                        location_byte_offset(sql, slice[end].span.start)
                    } else {
                        tokens
                            .get(stmt_end)
                            .and_then(|semi| location_byte_offset(sql, semi.span.start))
                            .or(Some(sql.len()))
                    };
                    if let Some(end_offset) = end_offset {
                        replacements.push((start_offset, end_offset, "SHOW TABLES".to_string()));
                        extras.push((current_index, stmt));
                    }
                    i = stmt_end;
                    continue;
                }
            }
        }
        i += 1;
    }
    if replacements.is_empty() {
        return Ok((sql.to_string(), extras));
    }
    let mut out = String::with_capacity(sql.len());
    let mut last = 0usize;
    for (start, end, replacement) in replacements {
        if start < last || end > sql.len() || start > end {
            continue;
        }
        out.push_str(&sql[last..start]);
        out.push_str(&replacement);
        last = end;
    }
    out.push_str(&sql[last..]);
    Ok((out, extras))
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

/// Value token of a user option (`IDENTIFIED BY` password, `COMMENT`,
/// `IDENTIFIED WITH` plugin, …): a quoted literal or one identifier/number.
/// A missing value yields an empty string without consuming a token, matching
/// the legacy byte reader.
fn user_ddl_value_token(tokens: &[TokenWithSpan], index: usize) -> (String, usize) {
    match tokens
        .get(index)
        .and_then(|token| grant_quoted_or_ident_token(&token.token))
    {
        Some(value) => (value, index + 1),
        None => (String::new(), index),
    }
}

fn user_ddl_uint_token(tokens: &[TokenWithSpan], index: usize) -> Option<u64> {
    match &tokens.get(index)?.token {
        Token::Number(value, _)
            if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) =>
        {
            value.parse::<u64>().ok()
        }
        _ => None,
    }
}

fn required_user_identity_tokens(
    tokens: &[TokenWithSpan],
    start: usize,
) -> Result<(UserIdentity, usize), Error> {
    match parse_grant_user_identity_tokens(tokens, start)? {
        Some(found) => Ok(found),
        None => Err(missing_grant_user_error()),
    }
}

/// Parse the user-attribute suffix shared by `CREATE USER` and `ALTER USER`:
/// `IDENTIFIED [WITH 'plugin'] [BY 'pwd'|AS 'hash']` / `REQUIRE …` /
/// `COMMENT '…'` / `RESOURCE GROUP name` / `PASSWORD EXPIRE …` /
/// `PASSWORD HISTORY n` / `PASSWORD REUSE INTERVAL n DAY`, in any order.
/// Returns the options and the index of the first unconsumed token.
fn parse_user_options_tokens(
    tokens: &[TokenWithSpan],
    start: usize,
) -> Result<(ParsedUserOptions, usize), Error> {
    let mut opts = ParsedUserOptions::default();
    let mut i = start;
    loop {
        i = next_non_trivia_token(tokens, i);
        if i >= tokens.len() {
            break;
        }
        if binding_word_is(tokens, i, "IDENTIFIED") {
            let mut j = next_non_trivia_token(tokens, i + 1);
            if binding_word_is(tokens, j, "WITH") {
                let plugin_idx = next_non_trivia_token(tokens, j + 1);
                let (plugin, after_plugin) = user_ddl_value_token(tokens, plugin_idx);
                if plugin.is_empty() {
                    return Err(Error::unsupported("IDENTIFIED WITH without plugin"));
                }
                opts.auth_plugin = Some(plugin);
                j = next_non_trivia_token(tokens, after_plugin);
                if binding_word_is(tokens, j, "BY") {
                    let pwd_idx = next_non_trivia_token(tokens, j + 1);
                    let (pwd, after_pwd) = user_ddl_value_token(tokens, pwd_idx);
                    opts.auth = Some(pwd);
                    opts.auth_is_hash = false;
                    j = next_non_trivia_token(tokens, after_pwd);
                } else if binding_word_is(tokens, j, "AS") {
                    let hash_idx = next_non_trivia_token(tokens, j + 1);
                    let (hash, after_hash) = user_ddl_value_token(tokens, hash_idx);
                    opts.auth = Some(hash);
                    opts.auth_is_hash = true;
                    j = next_non_trivia_token(tokens, after_hash);
                }
                i = j;
                continue;
            }
            if !binding_word_is(tokens, j, "BY") {
                return Err(Error::unsupported("IDENTIFIED without BY"));
            }
            let mut k = next_non_trivia_token(tokens, j + 1);
            if binding_word_is(tokens, k, "PASSWORD") {
                k = next_non_trivia_token(tokens, k + 1);
            }
            let (pwd, after_pwd) = user_ddl_value_token(tokens, k);
            opts.auth = Some(pwd);
            i = next_non_trivia_token(tokens, after_pwd);
            continue;
        }
        if binding_word_is(tokens, i, "REQUIRE") {
            let (clause, after) = parse_require_clause_tokens(tokens, i + 1)?;
            opts.require = Some(clause);
            i = next_non_trivia_token(tokens, after);
            continue;
        }
        if binding_word_is(tokens, i, "COMMENT") {
            let value_idx = next_non_trivia_token(tokens, i + 1);
            let (text, after) = user_ddl_value_token(tokens, value_idx);
            opts.comment = Some(text);
            i = next_non_trivia_token(tokens, after);
            continue;
        }
        if binding_word_is(tokens, i, "ATTRIBUTE") {
            let value_idx = next_non_trivia_token(tokens, i + 1);
            let (text, after) = user_ddl_value_token(tokens, value_idx);
            opts.attribute = Some(text);
            i = next_non_trivia_token(tokens, after);
            continue;
        }
        if binding_word_is(tokens, i, "RESOURCE") {
            let group_kw = next_non_trivia_token(tokens, i + 1);
            if !binding_word_is(tokens, group_kw, "GROUP") {
                return Err(Error::unsupported("RESOURCE without GROUP"));
            }
            let value_idx = next_non_trivia_token(tokens, group_kw + 1);
            let (group, after) = user_ddl_value_token(tokens, value_idx);
            opts.resource_group = Some(group);
            i = next_non_trivia_token(tokens, after);
            continue;
        }
        if binding_word_is(tokens, i, "PASSWORD") {
            let after = next_non_trivia_token(tokens, i + 1);
            if binding_word_is(tokens, after, "EXPIRE") {
                let mut j = next_non_trivia_token(tokens, after + 1);
                if binding_word_is(tokens, j, "DEFAULT") {
                    opts.password_expire = Some(PasswordExpireOption::Default);
                    j = next_non_trivia_token(tokens, j + 1);
                } else if binding_word_is(tokens, j, "NEVER") {
                    opts.password_expire = Some(PasswordExpireOption::Never);
                    j = next_non_trivia_token(tokens, j + 1);
                } else if binding_word_is(tokens, j, "INTERVAL") {
                    let value_idx = next_non_trivia_token(tokens, j + 1);
                    let Some(days) = user_ddl_uint_token(tokens, value_idx) else {
                        i = value_idx;
                        break;
                    };
                    let day_idx = next_non_trivia_token(tokens, value_idx + 1);
                    if !binding_word_is(tokens, day_idx, "DAY") {
                        i = day_idx;
                        break;
                    }
                    opts.password_expire = Some(PasswordExpireOption::Interval(days));
                    j = next_non_trivia_token(tokens, day_idx + 1);
                } else {
                    opts.password_expire = Some(PasswordExpireOption::Expire);
                }
                i = j;
                continue;
            }
            if binding_word_is(tokens, after, "HISTORY") {
                let value_idx = next_non_trivia_token(tokens, after + 1);
                if binding_word_is(tokens, value_idx, "DEFAULT") {
                    opts.password_history = Some(None);
                    i = next_non_trivia_token(tokens, value_idx + 1);
                    continue;
                }
                let Some(count) = user_ddl_uint_token(tokens, value_idx) else {
                    i = value_idx;
                    break;
                };
                opts.password_history = Some(Some(count));
                i = next_non_trivia_token(tokens, value_idx + 1);
                continue;
            }
            if binding_word_is(tokens, after, "REUSE") {
                let interval_idx = next_non_trivia_token(tokens, after + 1);
                if !binding_word_is(tokens, interval_idx, "INTERVAL") {
                    i = interval_idx;
                    break;
                }
                let value_idx = next_non_trivia_token(tokens, interval_idx + 1);
                if binding_word_is(tokens, value_idx, "DEFAULT") {
                    opts.password_reuse = Some(None);
                    i = next_non_trivia_token(tokens, value_idx + 1);
                    continue;
                }
                let Some(days) = user_ddl_uint_token(tokens, value_idx) else {
                    i = value_idx;
                    break;
                };
                let day_idx = next_non_trivia_token(tokens, value_idx + 1);
                if !binding_word_is(tokens, day_idx, "DAY") {
                    i = day_idx;
                    break;
                }
                opts.password_reuse = Some(Some(days));
                i = next_non_trivia_token(tokens, day_idx + 1);
                continue;
            }
        }
        break;
    }
    Ok((opts, i))
}

fn parse_create_user_tokens(
    sql: &str,
    slice: &[TokenWithSpan],
    after_user: usize,
) -> Result<(usize, SealdbStatement), Error> {
    let mut i = next_non_trivia_token(slice, after_user);
    let mut if_not_exists = false;
    if binding_word_is(slice, i, "IF") {
        let after_if = next_non_trivia_token(slice, i + 1);
        if binding_word_is(slice, after_if, "NOT") {
            let after_not = next_non_trivia_token(slice, after_if + 1);
            if binding_word_is(slice, after_not, "EXISTS") {
                i = next_non_trivia_token(slice, after_not + 1);
                if_not_exists = true;
            }
        }
    }
    let mut users = Vec::new();
    loop {
        i = next_non_trivia_token(slice, i);
        let (user, after_user) = required_user_identity_tokens(slice, i)?;
        let (opts, after_opts) = parse_user_options_tokens(slice, after_user)?;
        i = after_opts;
        users.push(opts.into_spec(user));
        if matches!(slice.get(i).map(|t| &t.token), Some(Token::Comma)) {
            i += 1;
            continue;
        }
        if i < slice.len() {
            return Err(unexpected_grant_suffix_error(sql, &slice[i]));
        }
        break;
    }
    if users.is_empty() {
        return Err(Error::unsupported("CREATE USER without users"));
    }
    Ok((
        i,
        SealdbStatement::CreateUser(CreateUserStmt {
            if_not_exists,
            users,
        }),
    ))
}

fn parse_alter_user_tokens(
    sql: &str,
    slice: &[TokenWithSpan],
    after_user: usize,
) -> Result<(usize, SealdbStatement), Error> {
    let mut i = next_non_trivia_token(slice, after_user);
    let mut if_exists = false;
    if binding_word_is(slice, i, "IF") {
        let after_if = next_non_trivia_token(slice, i + 1);
        if binding_word_is(slice, after_if, "EXISTS") {
            i = next_non_trivia_token(slice, after_if + 1);
            if_exists = true;
        }
    }
    let mut users = Vec::new();
    loop {
        i = next_non_trivia_token(slice, i);
        let (user, after_user) = required_user_identity_tokens(slice, i)?;
        // TiDB's grammar allows `IDENTIFIED BY '…'` after `USER()` /
        // `CURRENT_USER()`, but not the legacy `IDENTIFIED BY PASSWORD '…'`.
        if user.username.is_empty() && user.hostname.is_empty() {
            let j = next_non_trivia_token(slice, after_user);
            if binding_word_is(slice, j, "IDENTIFIED") {
                let by = next_non_trivia_token(slice, j + 1);
                if binding_word_is(slice, by, "BY") {
                    let pwd = next_non_trivia_token(slice, by + 1);
                    if binding_word_is(slice, pwd, "PASSWORD") {
                        return Err(unexpected_grant_suffix_error(sql, &slice[pwd]));
                    }
                }
            }
        }
        let (opts, after_opts) = parse_user_options_tokens(slice, after_user)?;
        users.push(opts.into_spec(user));
        i = after_opts;
        if matches!(slice.get(i).map(|t| &t.token), Some(Token::Comma)) {
            i += 1;
            continue;
        }
        if i < slice.len() {
            return Err(unexpected_grant_suffix_error(sql, &slice[i]));
        }
        break;
    }
    if users.is_empty() {
        return Err(Error::unsupported("ALTER USER without users"));
    }
    Ok((
        i,
        SealdbStatement::AlterUser(AlterUserStmt { if_exists, users }),
    ))
}

fn parse_user_list_tokens(
    tokens: &[TokenWithSpan],
    start: usize,
) -> Result<(Vec<UserIdentity>, usize), Error> {
    let mut users = Vec::new();
    let mut i = next_non_trivia_token(tokens, start);
    loop {
        i = next_non_trivia_token(tokens, i);
        if i >= tokens.len() || matches!(tokens[i].token, Token::SemiColon) {
            break;
        }
        match parse_grant_user_identity_tokens(tokens, i)? {
            Some((user, next)) => {
                users.push(user);
                i = next_non_trivia_token(tokens, next);
            }
            None => break,
        }
        if matches!(tokens.get(i).map(|t| &t.token), Some(Token::Comma)) {
            i += 1;
            continue;
        }
        break;
    }
    Ok((users, i))
}

fn parse_drop_user_tokens(
    slice: &[TokenWithSpan],
    after_user: usize,
) -> Result<(usize, SealdbStatement), Error> {
    let mut i = next_non_trivia_token(slice, after_user);
    let mut if_exists = false;
    if binding_word_is(slice, i, "IF") {
        let after_if = next_non_trivia_token(slice, i + 1);
        if binding_word_is(slice, after_if, "EXISTS") {
            i = next_non_trivia_token(slice, after_if + 1);
            if_exists = true;
        }
    }
    let (users, end) = parse_user_list_tokens(slice, i)?;
    if users.is_empty() {
        return Err(Error::unsupported("DROP USER without users"));
    }
    Ok((
        end,
        SealdbStatement::DropUser(DropUserStmt { if_exists, users }),
    ))
}

fn parse_rename_user_tokens(
    slice: &[TokenWithSpan],
    after_user: usize,
) -> Result<(usize, SealdbStatement), Error> {
    let mut i = next_non_trivia_token(slice, after_user);
    let mut user_to_users = Vec::new();
    loop {
        i = next_non_trivia_token(slice, i);
        let (old_user, after_old) = required_user_identity_tokens(slice, i)?;
        let to_idx = next_non_trivia_token(slice, after_old);
        if !binding_word_is(slice, to_idx, "TO") {
            return Err(Error::unsupported("RENAME USER without TO"));
        }
        let new_idx = next_non_trivia_token(slice, to_idx + 1);
        let (new_user, after_new) = required_user_identity_tokens(slice, new_idx)?;
        user_to_users.push(UserToUser { old_user, new_user });
        i = next_non_trivia_token(slice, after_new);
        if matches!(slice.get(i).map(|t| &t.token), Some(Token::Comma)) {
            i += 1;
            continue;
        }
        break;
    }
    Ok((
        i,
        SealdbStatement::RenameUser(RenameUserStmt { user_to_users }),
    ))
}

/// Rewrite `CREATE/ALTER/DROP/RENAME USER` and `SHOW CREATE USER` statements
/// to plain `SHOW TABLES` stubs on a tokenized view of `sql` and return
/// `(statement ordinal, structured statement)` for each rewritten statement.
pub(crate) fn rewrite_user_ddl(
    sql: &str,
) -> Result<(String, Vec<(usize, SealdbStatement)>), Error> {
    if !sql_contains_ignore_case(sql, "user")
        || !(sql_contains_ignore_case(sql, "create")
            || sql_contains_ignore_case(sql, "alter")
            || sql_contains_ignore_case(sql, "drop")
            || sql_contains_ignore_case(sql, "show")
            || sql_contains_ignore_case(sql, "rename"))
    {
        return Ok((sql.to_string(), Vec::new()));
    }
    let dialect = TiDBDialect::new();
    let Ok(tokens) = Tokenizer::new(&dialect, sql)
        .with_unescape(true)
        .tokenize_with_location()
    else {
        return Ok((sql.to_string(), Vec::new()));
    };
    let mut replacements: Vec<(usize, usize)> = Vec::new();
    let mut extras: Vec<(usize, SealdbStatement)> = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut stmt_index = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            let current_index = stmt_index;
            stmt_index += 1;
            let stmt_end = tokens[i..]
                .iter()
                .position(|t| matches!(t.token, Token::SemiColon))
                .map_or(tokens.len(), |rel| i + rel);
            let slice = &tokens[i..stmt_end];
            let parsed: Result<Option<(usize, SealdbStatement)>, Error> =
                if binding_word_is(slice, 0, "CREATE") {
                    let after = next_non_trivia_token(slice, 1);
                    if binding_word_is(slice, after, "USER") {
                        parse_create_user_tokens(sql, slice, after + 1).map(Some)
                    } else {
                        Ok(None)
                    }
                } else if binding_word_is(slice, 0, "ALTER") {
                    let after = next_non_trivia_token(slice, 1);
                    if binding_word_is(slice, after, "USER") {
                        parse_alter_user_tokens(sql, slice, after + 1).map(Some)
                    } else {
                        Ok(None)
                    }
                } else if binding_word_is(slice, 0, "DROP") {
                    let after = next_non_trivia_token(slice, 1);
                    if binding_word_is(slice, after, "USER") {
                        parse_drop_user_tokens(slice, after + 1).map(Some)
                    } else {
                        Ok(None)
                    }
                } else if binding_word_is(slice, 0, "RENAME") {
                    let after = next_non_trivia_token(slice, 1);
                    if binding_word_is(slice, after, "USER") {
                        parse_rename_user_tokens(slice, after + 1).map(Some)
                    } else {
                        Ok(None)
                    }
                } else if binding_word_is(slice, 0, "SHOW") {
                    let after_show = next_non_trivia_token(slice, 1);
                    if binding_word_is(slice, after_show, "CREATE") {
                        let after_create = next_non_trivia_token(slice, after_show + 1);
                        if binding_word_is(slice, after_create, "USER") {
                            required_user_identity_tokens(slice, after_create + 1).map(
                                |(user, end)| {
                                    Some((
                                        end,
                                        SealdbStatement::Show(ShowStmt {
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
                                        }),
                                    ))
                                },
                            )
                        } else {
                            Ok(None)
                        }
                    } else {
                        Ok(None)
                    }
                } else {
                    Ok(None)
                };
            let parsed = parsed?;
            if let Some((consumed, stmt)) = parsed
                && let (Some(start_offset), Some(end_offset)) = (
                    location_byte_offset(sql, token.span.start),
                    tokens
                        .get(i + consumed.saturating_sub(1))
                        .and_then(|last| location_byte_offset(sql, last.span.end)),
                )
            {
                replacements.push((start_offset, end_offset));
                extras.push((current_index, stmt));
                i += consumed;
                continue;
            }
        }
        i += 1;
    }
    if replacements.is_empty() {
        return Ok((sql.to_string(), extras));
    }
    let mut out = String::with_capacity(sql.len());
    let mut last = 0usize;
    for (start, end) in replacements {
        if start < last || end > sql.len() || start > end {
            continue;
        }
        out.push_str(&sql[last..start]);
        out.push_str("SHOW TABLES");
        last = end;
    }
    out.push_str(&sql[last..]);
    Ok((out, extras))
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
    let [Statement::Query(query)] = stmts.as_slice() else {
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

/// MySQL `UPDATE t1, (SELECT ...) t2 SET ...` — sqlparser only accepts a single
/// table-with-joins before SET. Rewrite the simple derived-table arm into a
/// JOIN against its base table when the subquery is a plain projection and
/// return the derived aliases that need to be tracked by lowering.
pub(crate) fn rewrite_update_comma_join(sql: &str) -> Result<(String, Vec<String>), Error> {
    if !sql_contains_ignore_case(sql, "update") {
        return Ok((sql.to_string(), Vec::new()));
    }
    let dialect = TiDBDialect::new();
    let Ok(tokens) = Tokenizer::new(&dialect, sql)
        .with_unescape(true)
        .tokenize_with_location()
    else {
        return Ok((sql.to_string(), Vec::new()));
    };
    let mut replacements: Vec<(usize, usize, String)> = Vec::new();
    let mut aliases: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        if !token_is_unquoted_word(&tokens[i].token, "UPDATE") {
            i += 1;
            continue;
        }
        let mut depth = 0i32;
        let mut set_idx = None;
        let mut j = i + 1;
        while j < tokens.len() {
            match &tokens[j].token {
                Token::LParen => depth += 1,
                Token::RParen => depth -= 1,
                Token::SemiColon => break,
                token if depth == 0 && token_is_unquoted_word(token, "SET") => {
                    set_idx = Some(j);
                    break;
                }
                _ => {}
            }
            j += 1;
        }
        let Some(set_idx) = set_idx else {
            i += 1;
            continue;
        };
        let mut commas = Vec::new();
        let mut comma_depth = 0i32;
        for (idx, token) in tokens.iter().enumerate().take(set_idx).skip(i + 1) {
            match &token.token {
                Token::LParen => comma_depth += 1,
                Token::RParen => comma_depth -= 1,
                Token::Comma if comma_depth == 0 => commas.push(idx),
                _ => {}
            }
        }
        if commas.is_empty() {
            i += 1;
            continue;
        }
        let Some(start_offset) = location_byte_offset(sql, tokens[i].span.start) else {
            i += 1;
            continue;
        };
        let Some(set_offset) = location_byte_offset(sql, tokens[set_idx].span.start) else {
            i += 1;
            continue;
        };
        let mut comma_offsets = Vec::with_capacity(commas.len());
        let mut offsets_ok = true;
        for &comma in &commas {
            if let Some(start) = location_byte_offset(sql, tokens[comma].span.start)
                && let Some(end) = location_byte_offset(sql, tokens[comma].span.end)
            {
                comma_offsets.push((start, end));
            } else {
                offsets_ok = false;
                break;
            }
        }
        if !offsets_ok {
            i += 1;
            continue;
        }
        let mut fragment = String::new();
        fragment.push_str(&sql[start_offset..comma_offsets[0].0]);
        let mut statement_aliases = Vec::new();
        let mut rewrite_ok = true;
        for (pos, &(_, comma_end)) in comma_offsets.iter().enumerate() {
            let arm_end = comma_offsets
                .get(pos + 1)
                .map_or(set_offset, |(start, _)| *start);
            let arm = &sql[comma_end..arm_end];
            let (text, cond) = match rewrite_simple_derived_update_side(arm) {
                Some(right) => {
                    if let Some(alias) = derived_update_alias(arm) {
                        statement_aliases.push(alias);
                    }
                    right
                }
                None => match simple_update_table_side(arm) {
                    Some(right) => (right, None),
                    // A derived arm the flattener cannot follow (DISTINCT,
                    // aggregation, …) stays a subquery: the JOIN keeps its own
                    // scope, and lowering turns it into an inline CTE.
                    None if is_derived_update_side(arm) => (arm.trim().to_string(), None),
                    None => {
                        rewrite_ok = false;
                        break;
                    }
                },
            };
            fragment.push_str(" JOIN ");
            fragment.push_str(&text);
            match cond {
                // A derived table with a `WHERE` is flattened into its base
                // table; its predicate joins as the ON condition (inner join,
                // so this is equivalent to merging it into the outer WHERE).
                Some(cond) => fragment.push_str(&format!(" ON ({cond}) ")),
                None => fragment.push_str(" ON TRUE "),
            }
        }
        if !rewrite_ok {
            i += 1;
            continue;
        }
        replacements.push((start_offset, set_offset, fragment));
        aliases.extend(statement_aliases);
        i = set_idx;
    }
    if replacements.is_empty() {
        return Ok((sql.to_string(), aliases));
    }
    let mut out = String::with_capacity(sql.len());
    let mut last = 0usize;
    for (start, end, fragment) in replacements {
        if start < last || end > sql.len() || start > end {
            continue;
        }
        out.push_str(&sql[last..start]);
        out.push_str(&fragment);
        last = end;
    }
    out.push_str(&sql[last..]);
    Ok((out, aliases))
}

fn create_table_is_temporary_tokens(tokens: &[TokenWithSpan], create: usize) -> bool {
    let mut i = next_non_trivia_token(tokens, create + 1);
    if tokens
        .get(i)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "GLOBAL"))
    {
        i = next_non_trivia_token(tokens, i + 1);
    }
    tokens
        .get(i)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "TEMPORARY"))
}

fn token_range_source_text_trimmed(
    sql: &str,
    tokens: &[TokenWithSpan],
    first: usize,
    last: usize,
) -> Option<String> {
    let start = location_byte_offset(sql, tokens.get(first)?.span.start)?;
    let end = location_byte_offset(sql, tokens.get(last)?.span.end)?;
    if start >= end {
        return None;
    }
    let text = sql.get(start..end)?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn ttl_option_value_tokens(
    sql: &str,
    tokens: &[TokenWithSpan],
    start: usize,
    stmt_end: usize,
) -> (String, Option<usize>, usize) {
    let idx = next_non_trivia_token(tokens, start);
    if idx >= stmt_end || matches!(tokens[idx].token, Token::SemiColon | Token::Comma) {
        return (String::new(), None, idx);
    }
    match &tokens[idx].token {
        Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => {
            (value.clone(), Some(idx), idx + 1)
        }
        _ => {
            let mut end = idx;
            while end < stmt_end
                && !matches!(
                    tokens[end].token,
                    Token::Whitespace(_) | Token::Comma | Token::SemiColon
                )
            {
                end += 1;
            }
            let raw =
                token_range_source_text_trimmed(sql, tokens, idx, end - 1).unwrap_or_default();
            (raw, Some(end - 1), end)
        }
    }
}

fn ttl_expr_boundary_tokens(tokens: &[TokenWithSpan], index: usize) -> bool {
    for keyword in [
        "PARTITION",
        "ENGINE",
        "DEFAULT",
        "CHARSET",
        "COLLATE",
        "COMMENT",
        "TTL_ENABLE",
        "TTL_JOB_INTERVAL",
    ] {
        if tokens
            .get(index)
            .is_some_and(|t| token_is_unquoted_word(&t.token, keyword))
        {
            return true;
        }
    }
    if tokens
        .get(index)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "TTL"))
    {
        let next = next_non_trivia_token(tokens, index + 1);
        if matches!(tokens.get(next).map(|t| &t.token), Some(Token::Eq)) {
            return true;
        }
    }
    false
}

/// Strip TiDB `TTL = expr` / `TTL_ENABLE = …` / `TTL_JOB_INTERVAL = …` table
/// options from CREATE TABLE on the token stream and record the TTL per
/// CREATE TABLE. Repeated options keep the last value (TiDB semantics).
fn normalize_create_table_ttl_tokens(
    sql: &str,
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, Vec<Option<TtlInfo>>, Option<Error>) {
    if !sql_contains_ignore_case(sql, "create") {
        return (tokens, Vec::new(), None);
    }
    let mut removals: Vec<(usize, usize)> = Vec::new();
    let mut ttls: Vec<Option<TtlInfo>> = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            if token_is_unquoted_word(&token.token, "CREATE")
                && let Some(open) = create_table_affinity_open(&tokens, i)
                && let Some(close) = matching_token_paren(&tokens, open)
            {
                let temporary = create_table_is_temporary_tokens(&tokens, i);
                let stmt_end = tokens[close + 1..]
                    .iter()
                    .position(|t| matches!(t.token, Token::SemiColon))
                    .map_or(tokens.len(), |rel| close + 1 + rel);
                let mut ttl: Option<TtlInfo> = None;
                let mut enable: Option<bool> = None;
                let mut interval: Option<String> = None;
                let mut j = next_non_trivia_token(&tokens, close + 1);
                while j < stmt_end {
                    let is_enable = token_is_unquoted_word(&tokens[j].token, "TTL_ENABLE");
                    let is_interval = token_is_unquoted_word(&tokens[j].token, "TTL_JOB_INTERVAL");
                    if is_enable || is_interval {
                        let eq = next_non_trivia_token(&tokens, j + 1);
                        if matches!(tokens.get(eq).map(|t| &t.token), Some(Token::Eq)) {
                            let value_start = next_non_trivia_token(&tokens, eq + 1);
                            let (value, last, next) =
                                ttl_option_value_tokens(sql, &tokens, value_start, stmt_end);
                            let last = last.unwrap_or(eq);
                            removals.push((j, last));
                            if is_enable {
                                enable = Some(value.eq_ignore_ascii_case("on") || value == "1");
                            } else {
                                interval = Some(value);
                            }
                            j = next_non_trivia_token(&tokens, next);
                            continue;
                        }
                    } else if token_is_unquoted_word(&tokens[j].token, "TTL") {
                        let eq = next_non_trivia_token(&tokens, j + 1);
                        if matches!(tokens.get(eq).map(|t| &t.token), Some(Token::Eq)) {
                            let expr_start = next_non_trivia_token(&tokens, eq + 1);
                            let mut end = expr_start;
                            let mut last_expr: Option<usize> = None;
                            while end < stmt_end {
                                match &tokens[end].token {
                                    Token::Whitespace(_) => {
                                        end += 1;
                                        continue;
                                    }
                                    Token::Comma | Token::SemiColon => break,
                                    _ if ttl_expr_boundary_tokens(&tokens, end) => break,
                                    _ => {
                                        last_expr = Some(end);
                                        end += 1;
                                    }
                                }
                            }
                            let raw = match last_expr {
                                Some(last) => {
                                    let first = next_non_trivia_token(&tokens, expr_start);
                                    token_range_source_text_trimmed(sql, &tokens, first, last)
                                        .unwrap_or_default()
                                }
                                None => String::new(),
                            };
                            ttl = Some(TtlInfo::new(normalize_ttl_expr(&raw)));
                            let last = last_expr.unwrap_or(eq);
                            removals.push((j, last));
                            j = next_non_trivia_token(&tokens, end);
                            continue;
                        }
                    }
                    j = next_non_trivia_token(&tokens, j + 1);
                }
                if ttl.is_none() && (enable.is_some() || interval.is_some()) {
                    let name = if enable.is_some() {
                        "TTL_ENABLE"
                    } else {
                        "TTL_JOB_INTERVAL"
                    };
                    return (
                        tokens,
                        ttls,
                        Some(Error::new(
                            ERR_TTL_NO_CONFIG,
                            format!("Cannot set {name} on a table without TTL config"),
                        )),
                    );
                }
                if let Some(mut ttl) = ttl {
                    if temporary {
                        return (
                            tokens,
                            ttls,
                            Some(Error::new(
                                ERR_TTL_TEMPORARY_TABLE,
                                "Set TTL for temporary table is not allowed",
                            )),
                        );
                    }
                    ttl.enable = enable.unwrap_or(true);
                    ttl.job_interval = interval.unwrap_or_else(|| "1h".to_string());
                    ttls.push(Some(ttl));
                } else {
                    ttls.push(None);
                }
                i = stmt_end.max(i + 1);
                continue;
            }
        }
        i += 1;
    }
    if removals.is_empty() {
        return (tokens, ttls, None);
    }
    let mut out = Vec::with_capacity(tokens.len());
    for (index, token) in tokens.into_iter().enumerate() {
        if !removals
            .iter()
            .any(|&(start, end)| index >= start && index <= end)
        {
            out.push(token);
        }
    }
    (out, ttls, None)
}

pub(crate) fn normalize_ttl_expr(raw: &str) -> String {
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

/// TiDB's MySQL-compatible syntax error prefix.
pub(crate) const SYNTAX_ERROR_PREFIX: &str = "You have an error in your SQL syntax; check the manual that \
     corresponds to your TiDB version for the right syntax to use";

pub(crate) fn tidb_syntax_error_at(sql: &str, pos: usize) -> Error {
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

/// Side effects recorded by the statement-level `ADMIN` normalization.
pub(crate) struct AdminDdlExtra {
    /// Operation named by the last rewritten `ADMIN` command.
    pub(crate) op: Option<AdminOp>,
    /// Target of the last rewritten `ADMIN RELOAD` command.
    pub(crate) reload: Option<AdminReloadKind>,
    /// `ADMIN SHOW DDL JOBS` statements rewritten to `SHOW TABLES` stubs:
    /// `(statement ordinal, optional row limit)`.
    pub(crate) show_ddl_jobs: Vec<(usize, Option<String>)>,
}

fn admin_keyword_at(tokens: &[TokenWithSpan], index: usize, expected: &str) -> bool {
    tokens
        .get(index)
        .is_some_and(|token| token_is_unquoted_word(&token.token, expected))
}

fn parse_admin_table_name(tokens: &[TokenWithSpan], start: usize) -> Option<(TableName, usize)> {
    let first_idx = next_non_trivia_token(tokens, start);
    let first = tokens
        .get(first_idx)
        .and_then(|token| ident_token_value(&token.token))?;
    if first.is_empty() {
        return None;
    }
    let after_first = next_non_trivia_token(tokens, first_idx + 1);
    if matches!(
        tokens.get(after_first).map(|token| &token.token),
        Some(Token::Period)
    ) {
        let second_idx = next_non_trivia_token(tokens, after_first + 1);
        let second = tokens
            .get(second_idx)
            .and_then(|token| ident_token_value(&token.token))?;
        if second.is_empty() {
            return None;
        }
        return Some((TableName::new(Some(first), second), second_idx + 1));
    }
    Some((TableName::new(None, first), first_idx + 1))
}

fn parse_admin_table_name_list(tokens: &[TokenWithSpan], start: usize) -> Option<Vec<TableName>> {
    let (first, mut end) = parse_admin_table_name(tokens, start)?;
    let mut tables = vec![first];
    loop {
        let next = next_non_trivia_token(tokens, end);
        if !matches!(
            tokens.get(next).map(|token| &token.token),
            Some(Token::Comma)
        ) {
            return Some(tables);
        }
        let (table, after) = parse_admin_table_name(tokens, next + 1)?;
        tables.push(table);
        end = after;
    }
}

fn parse_admin_ident_token(tokens: &[TokenWithSpan], start: usize) -> Option<(String, usize)> {
    let idx = next_non_trivia_token(tokens, start);
    let value = tokens
        .get(idx)
        .and_then(|token| ident_token_value(&token.token))?;
    (!value.is_empty()).then_some((value, idx + 1))
}

fn parse_admin_range_number(tokens: &[TokenWithSpan], start: usize) -> Option<(i64, usize)> {
    let mut idx = next_non_trivia_token(tokens, start);
    let negative = match tokens.get(idx).map(|token| &token.token) {
        Some(Token::Plus) => {
            idx = next_non_trivia_token(tokens, idx + 1);
            false
        }
        Some(Token::Minus) => {
            idx = next_non_trivia_token(tokens, idx + 1);
            true
        }
        _ => false,
    };
    let Token::Number(value, _) = &tokens.get(idx)?.token else {
        return None;
    };
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let text = if negative {
        format!("-{value}")
    } else {
        value.clone()
    };
    let number = text.parse::<i64>().ok()?;
    Some((number, idx + 1))
}

fn parse_admin_handle_ranges(tokens: &[TokenWithSpan], start: usize) -> Vec<(i64, i64)> {
    let mut ranges = Vec::new();
    let mut pos = next_non_trivia_token(tokens, start);
    while matches!(
        tokens.get(pos).map(|token| &token.token),
        Some(Token::LParen)
    ) {
        let Some((lo, after_lo)) = parse_admin_range_number(tokens, pos + 1) else {
            break;
        };
        let comma = next_non_trivia_token(tokens, after_lo);
        if !matches!(
            tokens.get(comma).map(|token| &token.token),
            Some(Token::Comma)
        ) {
            break;
        }
        let Some((hi, after_hi)) = parse_admin_range_number(tokens, comma + 1) else {
            break;
        };
        let rparen = next_non_trivia_token(tokens, after_hi);
        if !matches!(
            tokens.get(rparen).map(|token| &token.token),
            Some(Token::RParen)
        ) {
            break;
        }
        ranges.push((lo, hi));
        pos = next_non_trivia_token(tokens, rparen + 1);
        if matches!(
            tokens.get(pos).map(|token| &token.token),
            Some(Token::Comma)
        ) {
            pos = next_non_trivia_token(tokens, pos + 1);
        }
    }
    ranges
}

/// `ADMIN SHOW DDL JOBS [n]` row limit: only read when whitespace separates
/// `JOBS` from the digits (`JOBS10` is a single word and not a limit).
fn admin_show_ddl_jobs_limit(tokens: &[TokenWithSpan], start: usize) -> Option<String> {
    if !tokens
        .get(start)
        .is_some_and(|token| matches!(token.token, Token::Whitespace(_)))
    {
        return None;
    }
    let idx = next_non_trivia_token(tokens, start + 1);
    match tokens.get(idx).map(|token| &token.token) {
        Some(Token::Number(value, _)) if value.bytes().all(|b| b.is_ascii_digit()) => {
            Some(value.clone())
        }
        _ => None,
    }
}

/// Operation captured from one `ALTER TABLE` partition/table-option spec.
#[derive(Clone, Debug)]
pub(crate) enum AlterPartOp {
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

/// Replace MySQL `/*!NNNNN … */` comment delimiters and version prefix with
/// same-length spaces so the tokenizer yields inner tokens at their real
/// source offsets while the returned text still slices the original SQL.
fn mask_mysql_version_comments(sql: &str) -> String {
    if !sql.contains("/*!") {
        return sql.to_string();
    }
    let bytes = sql.as_bytes();
    let mut out = bytes.to_vec();
    let mask = |out: &mut Vec<u8>, idx: usize| {
        if out[idx] != b'\n' && out[idx] != b'\r' {
            out[idx] = b' ';
        }
    };
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        match bytes[i] {
            q @ (b'\'' | b'"' | b'`') => {
                i += 1;
                while i < len {
                    if bytes[i] == b'\\' && q != b'`' {
                        i = (i + 2).min(len);
                        continue;
                    }
                    if bytes[i] == q {
                        if i + 1 < len && bytes[i + 1] == q {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'-' if i + 1 < len && bytes[i + 1] == b'-' => {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'#' => {
                i += 1;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < len && bytes[i + 1] == b'*' => {
                if i + 2 < len && bytes[i + 2] == b'!' {
                    mask(&mut out, i);
                    mask(&mut out, i + 1);
                    let mut j = i + 2;
                    mask(&mut out, j);
                    j += 1;
                    while j < len && bytes[j].is_ascii_digit() {
                        mask(&mut out, j);
                        j += 1;
                    }
                    let mut k = j;
                    while k + 1 < len && !(bytes[k] == b'*' && bytes[k + 1] == b'/') {
                        k += 1;
                    }
                    if k + 1 < len {
                        mask(&mut out, k);
                        mask(&mut out, k + 1);
                        i = k + 2;
                    } else {
                        i = len;
                    }
                } else {
                    let mut k = i + 2;
                    while k + 1 < len && !(bytes[k] == b'*' && bytes[k + 1] == b'/') {
                        k += 1;
                    }
                    i = if k + 1 < len { k + 2 } else { len };
                }
            }
            _ => i += 1,
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| sql.to_string())
}

fn tokenize_partition_sql(sql: &str) -> Option<Vec<TokenWithSpan>> {
    let masked = mask_mysql_version_comments(sql);
    let dialect = TiDBDialect::new();
    Tokenizer::new(&dialect, &masked)
        .with_unescape(true)
        .tokenize_with_location()
        .ok()
}

fn partition_token_start(sql: &str, tokens: &[TokenWithSpan], index: usize) -> Option<usize> {
    location_byte_offset(sql, tokens.get(index)?.span.start)
}

fn partition_token_end(sql: &str, tokens: &[TokenWithSpan], index: usize) -> Option<usize> {
    location_byte_offset(sql, tokens.get(index)?.span.end)
}

fn partition_skip_ws_bytes(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn partition_word_at(tokens: &[TokenWithSpan], index: usize, stop: usize, expected: &str) -> bool {
    index < stop
        && tokens
            .get(index)
            .is_some_and(|token| token_is_unquoted_word(&token.token, expected))
}

/// Identifier value at `index` in the same shape as the byte-level
/// `read_ident` helper (word, quoted identifier/string, or bare digits).
fn partition_ident_token(
    tokens: &[TokenWithSpan],
    index: usize,
    stop: usize,
) -> Option<(String, usize)> {
    if index >= stop {
        return None;
    }
    let value = match &tokens.get(index)?.token {
        Token::Word(word) => word.value.clone(),
        Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => value.clone(),
        Token::Number(value, false) if value.bytes().all(|b| b.is_ascii_digit()) => value.clone(),
        _ => return None,
    };
    Some((value, index + 1))
}

fn partition_name_list_tokens(
    tokens: &[TokenWithSpan],
    start: usize,
    stop: usize,
) -> (Vec<String>, usize) {
    let mut names = Vec::new();
    let mut j = next_non_trivia_token(tokens, start);
    while let Some((name, next)) = partition_ident_token(tokens, j, stop) {
        if name.is_empty() {
            break;
        }
        names.push(name);
        j = next_non_trivia_token(tokens, next);
        if j < stop && matches!(tokens.get(j).map(|t| &t.token), Some(Token::Comma)) {
            j = next_non_trivia_token(tokens, j + 1);
            continue;
        }
        break;
    }
    (names, j)
}

fn partition_next_nontrivia_offset(sql: &str, tokens: &[TokenWithSpan], from_byte: usize) -> usize {
    for token in tokens {
        if matches!(token.token, Token::Whitespace(_)) {
            continue;
        }
        if let Some(start) = location_byte_offset(sql, token.span.start)
            && start >= from_byte
        {
            return start;
        }
    }
    from_byte.min(sql.len())
}

fn apply_partition_replacements(sql: &str, replacements: &[(usize, usize, String)]) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut last = 0usize;
    for (start, end, replacement) in replacements {
        if *start < last || *start > *end || *end > sql.len() {
            continue;
        }
        out.push_str(&sql[last..*start]);
        out.push_str(replacement);
        last = *end;
    }
    out.push_str(&sql[last..]);
    out
}

/// Strip TiDB/MySQL `PARTITION BY …` clauses from `CREATE TABLE` statements on
/// the token stream and return the parsed partition option per CREATE TABLE.
/// Versioned comments (`/*!50100 PARTITION … */`) are handled as their expanded
/// token stream while preserving source offsets.
pub(crate) fn rewrite_create_table_partitions(
    sql: &str,
) -> Result<(String, Vec<Option<PartitionOption>>), Error> {
    if !sql_contains_ignore_case(sql, "create") {
        return Ok((sql.to_string(), Vec::new()));
    }
    let Some(tokens) = tokenize_partition_sql(sql) else {
        return Ok((sql.to_string(), Vec::new()));
    };
    let bytes = sql.as_bytes();
    let mut replacements: Vec<(usize, usize, String)> = Vec::new();
    let mut partitions: Vec<Option<PartitionOption>> = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            i += 1;
            continue;
        }
        if !at_statement_start {
            i += 1;
            continue;
        }
        at_statement_start = false;
        if !token_is_unquoted_word(&token.token, "CREATE") {
            i += 1;
            continue;
        }
        let Some(open) = create_table_affinity_open(&tokens, i) else {
            i += 1;
            continue;
        };
        let Some(close) = matching_token_paren(&tokens, open) else {
            i += 1;
            continue;
        };
        let stmt_end = tokens[close + 1..]
            .iter()
            .position(|t| matches!(t.token, Token::SemiColon))
            .map_or(tokens.len(), |rel| close + 1 + rel);
        let mut part_token = None;
        let mut j = next_non_trivia_token(&tokens, close + 1);
        let mut depth = 0i32;
        while j < stmt_end {
            match &tokens[j].token {
                Token::LParen => depth += 1,
                Token::RParen => {
                    if depth > 0 {
                        depth -= 1;
                    }
                }
                _ if depth == 0 && token_is_unquoted_word(&tokens[j].token, "PARTITION") => {
                    let by = next_non_trivia_token(&tokens, j + 1);
                    if by < stmt_end && token_is_unquoted_word(&tokens[by].token, "BY") {
                        part_token = Some((j, by));
                        break;
                    }
                }
                _ => {}
            }
            j = next_non_trivia_token(&tokens, j + 1);
        }
        if let Some((part, by)) = part_token {
            let part_start = partition_token_start(sql, &tokens, part)
                .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "invalid PARTITION BY position"))?;
            let by_end = partition_token_end(sql, &tokens, by)
                .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "invalid PARTITION BY position"))?;
            let start = partition_skip_ws_bytes(bytes, by_end);
            let (option, end) = super::lower::parse_partition_by(bytes, start)?;
            if end < part_start || end > sql.len() {
                return Err(Error::new(ERR_PARSE_ERROR, "invalid PARTITION BY"));
            }
            replacements.push((part_start, end, String::new()));
            partitions.push(Some(option));
        } else {
            partitions.push(None);
        }
        i = stmt_end.max(i + 1);
    }
    if replacements.is_empty() {
        return Ok((sql.to_string(), partitions));
    }
    Ok((apply_partition_replacements(sql, &replacements), partitions))
}

fn parse_alter_partition_op(
    sql: &str,
    tokens: &[TokenWithSpan],
    body: usize,
    stmt_end_idx: usize,
    byte_body: usize,
    stmt_end_byte: usize,
) -> Result<Option<(AlterPartOp, usize)>, Error> {
    let bytes = sql.as_bytes();
    let tnon = |idx: usize| next_non_trivia_token(tokens, idx);

    // `ALTER TABLE t engine=innodb, ROW_FORMAT=DYNAMIC` — a bare option list
    // sqlparser has no grammar for; keep the options as ignored specs.
    if byte_body <= stmt_end_byte
        && let Some(body_text) = sql.get(byte_body..stmt_end_byte)
        && let Some(options) = super::lower::parse_alter_table_options(body_text)
        && !(options.len() == 1 && options[0].0 == "COMMENT" && options[0].1.starts_with('\''))
    {
        if options
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("PRE_SPLIT_REGIONS"))
        {
            return Err(Error::new(
                ERR_UNSUPPORTED_DDL_OPERATION,
                "This type of ALTER TABLE is currently unsupported",
            ));
        }
        return Ok(Some((AlterPartOp::Options(options), stmt_end_byte)));
    }

    // `ALTER TABLE t [WITH|WITHOUT] VALIDATION`.
    if partition_word_at(tokens, body, stmt_end_idx, "WITH")
        || partition_word_at(tokens, body, stmt_end_idx, "WITHOUT")
    {
        let with = partition_word_at(tokens, body, stmt_end_idx, "WITH");
        let next = tnon(body + 1);
        if partition_word_at(tokens, next, stmt_end_idx, "VALIDATION") {
            return Ok(Some((AlterPartOp::Validation { with }, stmt_end_byte)));
        }
    }

    // `ALTER TABLE t ORDER BY <cols>`.
    if partition_word_at(tokens, body, stmt_end_idx, "ORDER") {
        let next = tnon(body + 1);
        if partition_word_at(tokens, next, stmt_end_idx, "BY") {
            return Ok(Some((AlterPartOp::OrderBy, stmt_end_byte)));
        }
    }

    // `ALTER TABLE t [PARTITION p] ATTRIBUTES [=] '<key=value>'|DEFAULT`.
    let attributes_match = if partition_word_at(tokens, body, stmt_end_idx, "PARTITION") {
        let after_part = tnon(body + 1);
        partition_ident_token(tokens, after_part, stmt_end_idx)
            .and_then(|(name, next)| {
                let after = tnon(next);
                (!name.is_empty() && partition_word_at(tokens, after, stmt_end_idx, "ATTRIBUTES"))
                    .then_some(())
            })
            .is_some()
    } else {
        partition_word_at(tokens, body, stmt_end_idx, "ATTRIBUTES")
    };
    if attributes_match
        && let Some((partition, attributes, _end)) =
            super::lower::parse_alter_attributes_spec(bytes, byte_body)?
    {
        return Ok(Some((
            AlterPartOp::Attributes {
                partition,
                attributes,
            },
            stmt_end_byte,
        )));
    }

    // `ALTER TABLE t PARTITION BY ... [UPDATE INDEXES (...)]`.
    if partition_word_at(tokens, body, stmt_end_idx, "PARTITION") {
        let after_part = tnon(body + 1);
        if partition_word_at(tokens, after_part, stmt_end_idx, "BY") {
            let after_by = partition_token_end(sql, tokens, after_part)
                .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "invalid PARTITION BY position"))?;
            let start = partition_skip_ws_bytes(bytes, after_by);
            let (option, spec_end) = super::lower::parse_partition_by(bytes, start)?;
            let update_from = partition_next_nontrivia_offset(sql, tokens, spec_end);
            let (update_indexes, _end) = super::lower::parse_update_indexes(bytes, update_from)?;
            return Ok(Some((
                AlterPartOp::Repartition {
                    option,
                    update_indexes,
                },
                stmt_end_byte,
            )));
        }
    }

    // `ALTER TABLE t ADD PARTITION (...)` / `ADD PARTITION PARTITIONS n`.
    if partition_word_at(tokens, body, stmt_end_idx, "ADD") {
        let add_next = tnon(body + 1);
        if partition_word_at(tokens, add_next, stmt_end_idx, "PARTITION") {
            let after_part = tnon(add_next + 1);
            if after_part < stmt_end_idx
                && matches!(
                    tokens.get(after_part).map(|t| &t.token),
                    Some(Token::LParen)
                )
            {
                let open_end = partition_token_end(sql, tokens, after_part)
                    .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "invalid ADD PARTITION"))?;
                match matching_token_paren(tokens, after_part) {
                    Some(close) => {
                        let close_start = partition_token_start(sql, tokens, close)
                            .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "invalid ADD PARTITION"))?;
                        let body_text = sql
                            .get(open_end..close_start)
                            .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "invalid ADD PARTITION"))?;
                        let defs =
                            super::lower::parse_add_partition_defs(body_text, bytes, open_end)?;
                        let close_end = partition_token_end(sql, tokens, close)
                            .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "invalid ADD PARTITION"))?;
                        let consumed = partition_skip_ws_bytes(bytes, close_end);
                        return Ok(Some((AlterPartOp::Add { defs, count: None }, consumed)));
                    }
                    None => {
                        // Unbalanced `ADD PARTITION (`: TiDB still fails inside
                        // the definition list first (e.g. an illegal `DEFAULT`).
                        let end = stmt_end_byte.min(sql.len());
                        let body_text = sql
                            .get(open_end..end)
                            .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "invalid ADD PARTITION"))?;
                        super::lower::parse_add_partition_defs(body_text, bytes, open_end)?;
                        return Err(Error::new(
                            ERR_PARSE_ERROR,
                            "You have an error in your SQL syntax; check the manual that corresponds to your TiDB version for the right syntax to use near \"ADD PARTITION\"",
                        ));
                    }
                }
            }
            if partition_word_at(tokens, after_part, stmt_end_idx, "PARTITIONS") {
                let after_partitions = partition_token_end(sql, tokens, after_part)
                    .ok_or_else(|| Error::unsupported("ADD PARTITION PARTITIONS"))?;
                let num_start = partition_skip_ws_bytes(bytes, after_partitions);
                let (num, _end) = super::lower::parse_u64_at(bytes, num_start)
                    .map_err(|_| Error::unsupported("ADD PARTITION PARTITIONS"))?;
                return Ok(Some((
                    AlterPartOp::Add {
                        defs: Vec::new(),
                        count: Some(num),
                    },
                    stmt_end_byte,
                )));
            }
            return Ok(Some((
                AlterPartOp::Add {
                    defs: Vec::new(),
                    count: None,
                },
                stmt_end_byte,
            )));
        }
    }

    // `ALTER TABLE t [PARTITION p] PLACEMENT POLICY [=] name|DEFAULT`.
    {
        let mut p = body;
        let mut partition = None;
        if partition_word_at(tokens, p, stmt_end_idx, "PARTITION") {
            let after_part = tnon(p + 1);
            if !partition_word_at(tokens, after_part, stmt_end_idx, "BY")
                && let Some((name, next)) = partition_ident_token(tokens, after_part, stmt_end_idx)
                && !name.is_empty()
            {
                let next = tnon(next);
                if partition_word_at(tokens, next, stmt_end_idx, "PLACEMENT") {
                    partition = Some(name);
                    p = next;
                }
            }
        }
        if partition_word_at(tokens, p, stmt_end_idx, "PLACEMENT") {
            let after_pl = tnon(p + 1);
            if partition_word_at(tokens, after_pl, stmt_end_idx, "POLICY") {
                let mut value_idx = tnon(after_pl + 1);
                if value_idx < stmt_end_idx
                    && matches!(tokens.get(value_idx).map(|t| &t.token), Some(Token::Eq))
                {
                    value_idx = tnon(value_idx + 1);
                }
                if value_idx < stmt_end_idx
                    && let Some(start) = partition_token_start(sql, tokens, value_idx)
                    && start < bytes.len()
                {
                    let (name, _after) = if matches!(bytes[start], b'\'' | b'"') {
                        super::lower::read_sql_string(bytes, start)?
                    } else {
                        super::lower::read_ident(bytes, start)
                    };
                    if !name.is_empty() {
                        let policy = if name.eq_ignore_ascii_case("default") {
                            None
                        } else {
                            Some(name)
                        };
                        return Ok(Some((
                            AlterPartOp::PlacementPolicy { partition, policy },
                            stmt_end_byte,
                        )));
                    }
                }
            }
        }
    }

    // `ALTER TABLE t DROP PARTITION [IF EXISTS] p0[, p1]`.
    if partition_word_at(tokens, body, stmt_end_idx, "DROP") {
        let after_drop = tnon(body + 1);
        if partition_word_at(tokens, after_drop, stmt_end_idx, "PARTITION") {
            let mut j = tnon(after_drop + 1);
            let mut if_exists = false;
            if partition_word_at(tokens, j, stmt_end_idx, "IF") {
                let after_if = tnon(j + 1);
                if partition_word_at(tokens, after_if, stmt_end_idx, "EXISTS") {
                    j = tnon(after_if + 1);
                    if_exists = true;
                }
            }
            let (names, next) = partition_name_list_tokens(tokens, j, stmt_end_idx);
            if names.is_empty() {
                return Err(Error::unsupported("DROP PARTITION without names"));
            }
            let consumed = if next < tokens.len() {
                partition_token_start(sql, tokens, next).unwrap_or(stmt_end_byte)
            } else {
                sql.len()
            };
            return Ok(Some((AlterPartOp::Drop { if_exists, names }, consumed)));
        }
    }

    // `ALTER TABLE t EXCHANGE PARTITION p WITH TABLE t2`.
    if partition_word_at(tokens, body, stmt_end_idx, "EXCHANGE") {
        let after_exchange = tnon(body + 1);
        if partition_word_at(tokens, after_exchange, stmt_end_idx, "PARTITION") {
            let mut j = tnon(after_exchange + 1);
            let Some((partition, next)) = partition_ident_token(tokens, j, stmt_end_idx) else {
                return Err(Error::unsupported("EXCHANGE PARTITION without name"));
            };
            if partition.is_empty() {
                return Err(Error::unsupported("EXCHANGE PARTITION without name"));
            }
            j = tnon(next);
            if !partition_word_at(tokens, j, stmt_end_idx, "WITH") {
                return Err(Error::unsupported("EXCHANGE PARTITION WITHOUT WITH"));
            }
            j = tnon(j + 1);
            if !partition_word_at(tokens, j, stmt_end_idx, "TABLE") {
                return Err(Error::unsupported("EXCHANGE PARTITION without TABLE"));
            }
            j = tnon(j + 1);
            let Some((first, next)) = partition_ident_token(tokens, j, stmt_end_idx) else {
                return Err(Error::unsupported("EXCHANGE PARTITION without table"));
            };
            if first.is_empty() {
                return Err(Error::unsupported("EXCHANGE PARTITION without table"));
            }
            let mut table = TableName::new(None, first);
            j = tnon(next);
            if j < stmt_end_idx && matches!(tokens.get(j).map(|t| &t.token), Some(Token::Period)) {
                let second_idx = tnon(j + 1);
                let second = partition_ident_token(tokens, second_idx, stmt_end_idx)
                    .map(|(name, _)| name)
                    .unwrap_or_default();
                table = TableName::new(Some(table.name), second);
            }
            return Ok(Some((
                AlterPartOp::Exchange { partition, table },
                stmt_end_byte,
            )));
        }
    }

    if let Some((spec, _end)) = super::lower::parse_alter_ttl_spec(bytes, sql, byte_body)? {
        return Ok(Some((AlterPartOp::Ttl(spec), stmt_end_byte)));
    }

    // `ALTER TABLE t REORGANIZE PARTITION p0, p1 INTO (...)`.
    if partition_word_at(tokens, body, stmt_end_idx, "REORGANIZE") {
        let reorg_next = tnon(body + 1);
        if partition_word_at(tokens, reorg_next, stmt_end_idx, "PARTITION") {
            let (names, mut j) =
                partition_name_list_tokens(tokens, tnon(reorg_next + 1), stmt_end_idx);
            if !partition_word_at(tokens, j, stmt_end_idx, "INTO") {
                return Err(Error::new(
                    sealdb_errno::ERR_UNSUPPORTED_DDL_OPERATION,
                    "Unsupported reorganize partition",
                ));
            }
            j = tnon(j + 1);
            if j >= stmt_end_idx || !matches!(tokens.get(j).map(|t| &t.token), Some(Token::LParen))
            {
                return Err(Error::unsupported("REORGANIZE PARTITION INTO list"));
            }
            let close = matching_token_paren(tokens, j)
                .ok_or_else(|| Error::unsupported("REORGANIZE PARTITION INTO list"))?;
            let open_end = partition_token_end(sql, tokens, j)
                .ok_or_else(|| Error::unsupported("REORGANIZE PARTITION INTO list"))?;
            let close_start = partition_token_start(sql, tokens, close)
                .ok_or_else(|| Error::unsupported("REORGANIZE PARTITION INTO list"))?;
            let body_text = sql
                .get(open_end..close_start)
                .ok_or_else(|| Error::unsupported("REORGANIZE PARTITION INTO list"))?;
            let defs = match super::lower::parse_add_partition_defs(body_text, bytes, open_end) {
                Ok(defs) => defs,
                Err(_) => super::lower::parse_range_defs(body_text, bytes, open_end)?,
            };
            return Ok(Some((
                AlterPartOp::ReorganizePartition { names, defs },
                stmt_end_byte,
            )));
        }
    }

    // `ALTER TABLE t TRUNCATE PARTITION p0[, p1]`.
    if partition_word_at(tokens, body, stmt_end_idx, "TRUNCATE") {
        let after_truncate = tnon(body + 1);
        if partition_word_at(tokens, after_truncate, stmt_end_idx, "PARTITION") {
            let (names, _j) =
                partition_name_list_tokens(tokens, tnon(after_truncate + 1), stmt_end_idx);
            if names.is_empty() {
                return Err(Error::unsupported("TRUNCATE PARTITION without names"));
            }
            return Ok(Some((AlterPartOp::TruncatePartition(names), stmt_end_byte)));
        }
    }

    // `ALTER TABLE t REMOVE PARTITIONING`.
    if partition_word_at(tokens, body, stmt_end_idx, "REMOVE") {
        let after_remove = tnon(body + 1);
        if partition_word_at(tokens, after_remove, stmt_end_idx, "PARTITIONING") {
            return Ok(Some((AlterPartOp::RemovePartitioning, stmt_end_byte)));
        }
    }

    // `ALTER TABLE t COALESCE PARTITION n`.
    if partition_word_at(tokens, body, stmt_end_idx, "COALESCE") {
        let after_coalesce = tnon(body + 1);
        if partition_word_at(tokens, after_coalesce, stmt_end_idx, "PARTITION") {
            let after_part = partition_token_end(sql, tokens, after_coalesce)
                .ok_or_else(|| Error::unsupported("COALESCE PARTITION count"))?;
            let num_start = partition_skip_ws_bytes(bytes, after_part);
            let (num, _end) = super::lower::parse_u64_at(bytes, num_start)
                .map_err(|_| Error::unsupported("COALESCE PARTITION count"))?;
            return Ok(Some((AlterPartOp::CoalescePartition(num), stmt_end_byte)));
        }
    }

    // `ALTER TABLE t ANALYZE PARTITION p0[, p1]`.
    if partition_word_at(tokens, body, stmt_end_idx, "ANALYZE") {
        let after_analyze = tnon(body + 1);
        if partition_word_at(tokens, after_analyze, stmt_end_idx, "PARTITION") {
            let (names, _j) =
                partition_name_list_tokens(tokens, tnon(after_analyze + 1), stmt_end_idx);
            return Ok(Some((AlterPartOp::AnalyzePartition(names), stmt_end_byte)));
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
        if partition_word_at(tokens, body, stmt_end_idx, kw) {
            let after_kw = tnon(body + 1);
            if partition_word_at(tokens, after_kw, stmt_end_idx, "PARTITION") {
                return Ok(Some((
                    AlterPartOp::Unsupported(msg.to_string()),
                    stmt_end_byte,
                )));
            }
        }
    }

    // INTERVAL ALTER: FIRST/LAST/MERGE FIRST/SPLIT MAXVALUE PARTITION.
    if let Some((op, end)) = super::lower::parse_interval_alter(bytes, byte_body)? {
        let consumed = partition_skip_ws_bytes(bytes, end);
        return Ok(Some((op, consumed)));
    }

    // `ALTER TABLE t CACHE` / `NOCACHE`.
    if partition_word_at(tokens, body, stmt_end_idx, "CACHE")
        || partition_word_at(tokens, body, stmt_end_idx, "NOCACHE")
    {
        let cached = partition_word_at(tokens, body, stmt_end_idx, "CACHE");
        if tnon(body + 1) >= stmt_end_idx {
            return Ok(Some((AlterPartOp::Cache(cached), stmt_end_byte)));
        }
    }

    // `ALTER TABLE t CONVERT TO CHARACTER SET <cs> [COLLATE <coll>]`.
    if partition_word_at(tokens, body, stmt_end_idx, "CONVERT") {
        let after_convert = tnon(body + 1);
        if partition_word_at(tokens, after_convert, stmt_end_idx, "TO") {
            let mut j = tnon(after_convert + 1);
            if partition_word_at(tokens, j, stmt_end_idx, "CHARACTER") {
                j = tnon(j + 1);
                if partition_word_at(tokens, j, stmt_end_idx, "SET") {
                    j = tnon(j + 1);
                }
            } else if partition_word_at(tokens, j, stmt_end_idx, "CHARSET") {
                j = tnon(j + 1);
            }
            if j < stmt_end_idx
                && let Some(start) = partition_token_start(sql, tokens, j)
            {
                let (charset, _after) = super::lower::read_ident(bytes, start);
                if !charset.is_empty() {
                    if !crate::charset::is_supported_charset(&charset) {
                        return Err(Error::new(
                            sealdb_errno::ERR_UNKNOWN_CHARACTER_SET,
                            format!("Unknown character set: '{charset}'"),
                        ));
                    }
                    let mut collate = None;
                    let after_charset = tnon(j + 1);
                    if partition_word_at(tokens, after_charset, stmt_end_idx, "COLLATE") {
                        let coll_idx = tnon(after_charset + 1);
                        if coll_idx < stmt_end_idx
                            && let Some(coll_start) = partition_token_start(sql, tokens, coll_idx)
                        {
                            let (name, _after) = super::lower::read_ident(bytes, coll_start);
                            if !name.is_empty() {
                                if let Some(err) = crate::charset::collation_validation_error(&name)
                                {
                                    return Err(err);
                                }
                                collate = Some(name);
                            }
                        }
                    }
                    return Ok(Some((
                        AlterPartOp::ConvertCharset {
                            charset: charset.to_ascii_lowercase(),
                            collate,
                        },
                        stmt_end_byte,
                    )));
                }
            }
        }
    }

    Ok(None)
}

/// Strip TiDB/MySQL partition and partition-maintenance specs from
/// `ALTER TABLE` statements on the token stream, returning one op slot per
/// ALTER TABLE statement (unknown specs stay `None` for sqlparser).
pub(crate) fn rewrite_alter_partitions(
    sql: &str,
) -> Result<(String, Vec<Option<AlterPartOp>>), Error> {
    if !sql_contains_ignore_case(sql, "alter") {
        return Ok((sql.to_string(), Vec::new()));
    }
    let Some(tokens) = tokenize_partition_sql(sql) else {
        return Ok((sql.to_string(), Vec::new()));
    };
    let mut replacements: Vec<(usize, usize, String)> = Vec::new();
    let mut ops: Vec<Option<AlterPartOp>> = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            i += 1;
            continue;
        }
        if !at_statement_start {
            i += 1;
            continue;
        }
        at_statement_start = false;
        if !token_is_unquoted_word(&token.token, "ALTER") {
            i += 1;
            continue;
        }
        let table_idx = next_non_trivia_token(&tokens, i + 1);
        if !tokens
            .get(table_idx)
            .is_some_and(|t| token_is_unquoted_word(&t.token, "TABLE"))
        {
            i += 1;
            continue;
        }
        let stmt_end_idx = tokens[i..]
            .iter()
            .position(|t| matches!(t.token, Token::SemiColon))
            .map_or(tokens.len(), |rel| i + rel);
        let stmt_end_byte = if stmt_end_idx < tokens.len() {
            partition_token_start(sql, &tokens, stmt_end_idx).unwrap_or(sql.len())
        } else {
            sql.len()
        };
        let name_start = next_non_trivia_token(&tokens, table_idx + 1);
        let Some(after_name_tok) = qualified_ident_tokens_end(&tokens, name_start) else {
            ops.push(None);
            i = stmt_end_idx.max(i + 1);
            continue;
        };
        let body = next_non_trivia_token(&tokens, after_name_tok);
        if body >= stmt_end_idx {
            ops.push(None);
            i = stmt_end_idx.max(i + 1);
            continue;
        }
        let Some(byte_body) = partition_token_start(sql, &tokens, body) else {
            ops.push(None);
            i = stmt_end_idx.max(i + 1);
            continue;
        };
        if byte_body > stmt_end_byte {
            ops.push(None);
            i = stmt_end_idx.max(i + 1);
            continue;
        }
        match parse_alter_partition_op(sql, &tokens, body, stmt_end_idx, byte_body, stmt_end_byte)?
        {
            Some((op, consumed)) => {
                let consumed = consumed.min(sql.len());
                if consumed >= byte_body {
                    replacements.push((byte_body, consumed, "ALGORITHM=DEFAULT".to_string()));
                    ops.push(Some(op));
                } else {
                    ops.push(None);
                }
            }
            None => ops.push(None),
        }
        i = stmt_end_idx.max(i + 1);
    }
    if replacements.is_empty() {
        return Ok((sql.to_string(), ops));
    }
    Ok((apply_partition_replacements(sql, &replacements), ops))
}

/// Rewrite statement-initial TiDB `ADMIN …` commands to `DO 0` (or a plain
/// `SHOW TABLES` stub for `ADMIN SHOW DDL JOBS`, with the row limit recorded
/// in [`AdminDdlExtra::show_ddl_jobs`]) on a tokenized view of `sql` and return
/// the operation for the session to apply.
///
/// `ADMIN CLEANUP TABLE LOCK` is left untouched: the misc allowlist pass lowers
/// it because it needs the table list.
pub(crate) fn rewrite_admin_show_ddl(sql: &str) -> Result<(String, AdminDdlExtra), Error> {
    let mut extra = AdminDdlExtra {
        op: None,
        reload: None,
        show_ddl_jobs: Vec::new(),
    };
    if !sql_contains_ignore_case(sql, "admin") {
        return Ok((sql.to_string(), extra));
    }
    let dialect = TiDBDialect::new();
    let Ok(tokens) = Tokenizer::new(&dialect, sql)
        .with_unescape(true)
        .tokenize_with_location()
    else {
        return Ok((sql.to_string(), extra));
    };
    let mut replacements: Vec<(usize, usize, String)> = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut stmt_index = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            at_statement_start = true;
            i += 1;
            continue;
        }
        if !at_statement_start {
            i += 1;
            continue;
        }
        at_statement_start = false;
        let current_index = stmt_index;
        stmt_index += 1;
        if !token_is_unquoted_word(&token.token, "ADMIN") {
            i += 1;
            continue;
        }
        let stmt_end = tokens[i + 1..]
            .iter()
            .position(|t| matches!(t.token, Token::SemiColon))
            .map_or(tokens.len(), |rel| i + 1 + rel);
        let after_admin = next_non_trivia_token(&tokens, i + 1);
        // `ADMIN CLEANUP TABLE LOCK <tables>` is lowered by the misc allowlist
        // pass, which needs the table list.
        if admin_keyword_at(&tokens, after_admin, "CLEANUP") {
            i = stmt_end.max(i + 1);
            continue;
        }
        let replacement: String = if admin_keyword_at(&tokens, after_admin, "SET")
            || admin_keyword_at(&tokens, after_admin, "UNSET")
        {
            let after_op = next_non_trivia_token(&tokens, after_admin + 1);
            let mut bdr: Option<AdminOp> = None;
            if admin_keyword_at(&tokens, after_admin, "SET") {
                if admin_keyword_at(&tokens, after_op, "BDR") {
                    let after_bdr = next_non_trivia_token(&tokens, after_op + 1);
                    if admin_keyword_at(&tokens, after_bdr, "ROLE") {
                        let role_idx = next_non_trivia_token(&tokens, after_bdr + 1);
                        if let Some(role) = tokens
                            .get(role_idx)
                            .and_then(|token| ident_token_value(&token.token))
                        {
                            if !role.eq_ignore_ascii_case("primary")
                                && !role.eq_ignore_ascii_case("secondary")
                            {
                                let role_start = tokens
                                    .get(role_idx)
                                    .and_then(|token| location_byte_offset(sql, token.span.start))
                                    .unwrap_or(sql.len());
                                return Err(tidb_syntax_error_at(sql, role_start));
                            }
                            bdr = Some(AdminOp::SetBdr(role));
                        }
                    }
                }
            } else if admin_keyword_at(&tokens, after_op, "BDR")
                && admin_keyword_at(
                    &tokens,
                    next_non_trivia_token(&tokens, after_op + 1),
                    "ROLE",
                )
            {
                bdr = Some(AdminOp::UnsetBdr);
            }
            extra.op = Some(bdr.unwrap_or(AdminOp::Other));
            "DO 0".to_string()
        } else if admin_keyword_at(&tokens, after_admin, "FLUSH") {
            let after_flush = next_non_trivia_token(&tokens, after_admin + 1);
            extra.op = Some(if admin_keyword_at(&tokens, after_flush, "SESSION") {
                AdminOp::FlushSessionPlanCache
            } else if admin_keyword_at(&tokens, after_flush, "GLOBAL") {
                AdminOp::FlushGlobalPlanCache
            } else {
                AdminOp::Other
            });
            "DO 0".to_string()
        } else if admin_keyword_at(&tokens, after_admin, "CHECK") {
            let after_check = next_non_trivia_token(&tokens, after_admin + 1);
            let mut op: Option<AdminOp> = None;
            if admin_keyword_at(&tokens, after_check, "TABLE")
                && let Some(tables) = parse_admin_table_name_list(&tokens, after_check + 1)
            {
                op = Some(AdminOp::CheckTable { tables });
            }
            if op.is_none()
                && admin_keyword_at(&tokens, after_check, "INDEX")
                && let Some((table, after_table)) = parse_admin_table_name(&tokens, after_check + 1)
                && let Some((index, after_index)) = parse_admin_ident_token(&tokens, after_table)
            {
                let ranges = parse_admin_handle_ranges(&tokens, after_index);
                op = Some(AdminOp::CheckIndex {
                    table,
                    index,
                    ranges,
                });
            }
            extra.op = Some(op.unwrap_or(AdminOp::Other));
            "DO 0".to_string()
        } else if admin_keyword_at(&tokens, after_admin, "CHECKSUM") {
            let after_checksum = next_non_trivia_token(&tokens, after_admin + 1);
            let mut op: Option<AdminOp> = None;
            if admin_keyword_at(&tokens, after_checksum, "TABLE")
                && let Some(tables) = parse_admin_table_name_list(&tokens, after_checksum + 1)
            {
                op = Some(AdminOp::ChecksumTable { tables });
            }
            extra.op = Some(op.unwrap_or(AdminOp::Other));
            "DO 0".to_string()
        } else if admin_keyword_at(&tokens, after_admin, "RECOVER") {
            let after_recover = next_non_trivia_token(&tokens, after_admin + 1);
            let mut op = AdminOp::Other;
            if admin_keyword_at(&tokens, after_recover, "INDEX")
                && let Some((table, after_table)) =
                    parse_admin_table_name(&tokens, after_recover + 1)
                && let Some((index, _)) = parse_admin_ident_token(&tokens, after_table)
            {
                op = AdminOp::RecoverIndex { table, index };
            }
            extra.op = Some(op);
            "DO 0".to_string()
        } else if admin_keyword_at(&tokens, after_admin, "RELOAD") {
            let after_reload = next_non_trivia_token(&tokens, after_admin + 1);
            if admin_keyword_at(&tokens, after_reload, "STATS_EXTENDED") {
                extra.op = Some(AdminOp::ReloadStatsExtended);
            } else {
                let kind = if admin_keyword_at(&tokens, after_reload, "OPT_RULE_BLACKLIST") {
                    AdminReloadKind::OptRuleBlacklist
                } else if admin_keyword_at(&tokens, after_reload, "EXPR_PUSHDOWN_BLACKLIST") {
                    AdminReloadKind::ExprPushdownBlacklist
                } else {
                    AdminReloadKind::Other
                };
                extra.reload = Some(kind);
                extra.op = Some(AdminOp::Other);
            }
            "DO 0".to_string()
        } else if admin_keyword_at(&tokens, after_admin, "SHOW") {
            let after_show = next_non_trivia_token(&tokens, after_admin + 1);
            let show_bdr = admin_keyword_at(&tokens, after_show, "BDR")
                && admin_keyword_at(
                    &tokens,
                    next_non_trivia_token(&tokens, after_show + 1),
                    "ROLE",
                );
            let show_ddl_jobs = admin_keyword_at(&tokens, after_show, "DDL")
                && admin_keyword_at(
                    &tokens,
                    next_non_trivia_token(&tokens, after_show + 1),
                    "JOBS",
                );
            if show_bdr {
                extra.op = Some(AdminOp::ShowBdr);
                "DO 0".to_string()
            } else if show_ddl_jobs {
                let jobs_idx = next_non_trivia_token(&tokens, after_show + 1);
                let limit = admin_show_ddl_jobs_limit(&tokens, jobs_idx + 1);
                extra.show_ddl_jobs.push((current_index, limit));
                "SHOW TABLES".to_string()
            } else {
                extra.op = Some(AdminOp::Other);
                "DO 0".to_string()
            }
        } else {
            extra.op = Some(AdminOp::Other);
            "DO 0".to_string()
        };
        let end_offset = if stmt_end < tokens.len() {
            location_byte_offset(sql, tokens[stmt_end].span.start)
        } else {
            Some(sql.len())
        };
        if let (Some(start_offset), Some(end_offset)) =
            (location_byte_offset(sql, token.span.start), end_offset)
        {
            replacements.push((start_offset, end_offset, replacement));
        }
        i = stmt_end.max(i + 1);
    }
    if replacements.is_empty() {
        return Ok((sql.to_string(), extra));
    }
    let mut out = String::with_capacity(sql.len());
    let mut last = 0usize;
    for (start, end, replacement) in replacements {
        if start < last || end > sql.len() || start > end {
            continue;
        }
        out.push_str(&sql[last..start]);
        out.push_str(&replacement);
        last = end;
    }
    out.push_str(&sql[last..]);
    Ok((out, extra))
}

/// Statement-initial TiDB/MySQL miscellaneous commands that sqlparser does not
/// parse: raw-captured administrative statements plus the small allowlisted
/// commands (`DO`, `SHUTDOWN`, `OPTIMIZE`, `LOCK TABLES`, …). Normalized on the
/// token stream; each matched statement is replaced by a plain `SHOW TABLES`
/// stub and its structured statement is returned keyed by statement ordinal.
fn normalize_misc_allowlist_tokens(
    sql: &str,
    tokens: Vec<TokenWithSpan>,
) -> (
    Vec<TokenWithSpan>,
    Vec<(usize, SealdbStatement)>,
    Option<Error>,
) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut ops: Vec<(usize, SealdbStatement)> = Vec::new();
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut stmt_index = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            out.push(token.clone());
            at_statement_start = true;
            i += 1;
            continue;
        }
        if !at_statement_start {
            out.push(token.clone());
            i += 1;
            continue;
        }
        at_statement_start = false;
        let current_index = stmt_index;
        stmt_index += 1;
        if !matches!(token.token, Token::Word(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        let stmt_end = tokens[i + 1..]
            .iter()
            .position(|t| matches!(t.token, Token::SemiColon))
            .map_or(tokens.len(), |rel| i + 1 + rel);
        let stmt = &tokens[i..stmt_end];
        let Some(stmt_start_offset) = location_byte_offset(sql, token.span.start) else {
            out.push(token.clone());
            i += 1;
            continue;
        };
        let stmt_end_offset = if stmt_end < tokens.len() {
            location_byte_offset(sql, tokens[stmt_end].span.start)
        } else {
            Some(sql.len())
        };
        let Some(stmt_end_offset) = stmt_end_offset else {
            out.push(token.clone());
            i += 1;
            continue;
        };
        let handled = match misc_dispatch(sql, stmt, stmt_start_offset, stmt_end_offset) {
            Ok(handled) => handled,
            Err(err) => {
                out.extend_from_slice(&tokens[i..]);
                return (out, ops, Some(err));
            }
        };
        if let Some((statement, consumed_end)) = handled {
            let consumed_end = consumed_end.min(stmt.len());
            let end_offset = if consumed_end < stmt.len() {
                location_byte_offset(sql, stmt[consumed_end].span.start)
            } else {
                Some(stmt_end_offset)
            };
            if let Some(end) = end_offset
                && stmt_start_offset <= end
            {
                let span = tokens[i].span;
                out.extend(show_tables_placeholder_tokens(span));
                ops.push((current_index, statement));
                out.extend_from_slice(&tokens[i + consumed_end..stmt_end]);
            } else {
                out.extend_from_slice(&tokens[i..stmt_end]);
            }
            i = stmt_end.max(i + 1);
        } else {
            out.push(token.clone());
            i += 1;
        }
    }
    (out, ops, None)
}

fn misc_take_ident(tokens: &[TokenWithSpan], start: usize) -> (String, usize) {
    let idx = next_non_trivia_token(tokens, start);
    match tokens
        .get(idx)
        .and_then(|token| ident_token_value(&token.token))
    {
        Some(value) => (value, idx + 1),
        None => (String::new(), idx),
    }
}

fn misc_parse_table_name(
    tokens: &[TokenWithSpan],
    start: usize,
) -> Result<(TableName, usize), Error> {
    let first_idx = next_non_trivia_token(tokens, start);
    let (first, after_first) = misc_take_ident(tokens, first_idx);
    if first.is_empty() {
        return Err(Error::new(ERR_PARSE_ERROR, "missing table name"));
    }
    let dot = next_non_trivia_token(tokens, after_first);
    if matches!(tokens.get(dot).map(|t| &t.token), Some(Token::Period)) {
        let second_idx = next_non_trivia_token(tokens, dot + 1);
        let (second, after_second) = misc_take_ident(tokens, second_idx);
        if second.is_empty() {
            return Err(Error::new(ERR_PARSE_ERROR, "missing table name after ."));
        }
        return Ok((TableName::new(Some(first), second), after_second));
    }
    Ok((TableName::new(None, first), after_first))
}

fn misc_parse_table_name_list(
    tokens: &[TokenWithSpan],
    start: usize,
) -> Result<(Vec<TableName>, usize), Error> {
    let mut tables = Vec::new();
    let mut pos = start;
    loop {
        let (table, after) = misc_parse_table_name(tokens, pos)?;
        tables.push(table);
        let next = next_non_trivia_token(tokens, after);
        if matches!(tokens.get(next).map(|t| &t.token), Some(Token::Comma)) {
            pos = next + 1;
            continue;
        }
        return Ok((tables, after));
    }
}

fn misc_source_after_token(sql: &str, token: &TokenWithSpan, end_offset: usize) -> String {
    let Some(start) = location_byte_offset(sql, token.span.end) else {
        return String::new();
    };
    if start > end_offset {
        return String::new();
    }
    sql.get(start..end_offset)
        .map(|text| text.trim().to_string())
        .unwrap_or_default()
}

fn misc_raw_source(sql: &str, start_offset: usize, end_offset: usize) -> String {
    sql.get(start_offset..end_offset)
        .map(|text| text.trim().to_string())
        .unwrap_or_default()
}

fn misc_take_string_literal(
    tokens: &[TokenWithSpan],
    index: usize,
) -> Result<(String, usize), Error> {
    match tokens.get(index).map(|token| &token.token) {
        Some(Token::SingleQuotedString(value)) | Some(Token::DoubleQuotedString(value)) => {
            Ok((value.clone(), index + 1))
        }
        _ => Err(Error::new(ERR_PARSE_ERROR, "expected string literal")),
    }
}

fn misc_statement_has_word(tokens: &[TokenWithSpan], word: &str) -> bool {
    tokens
        .iter()
        .any(|token| token_is_unquoted_word(&token.token, word))
}

fn misc_flashback_to_version(tokens: &[TokenWithSpan]) -> bool {
    for idx in 0..tokens.len() {
        if admin_keyword_at(tokens, idx, "TO") {
            let next = next_non_trivia_token(tokens, idx + 1);
            if admin_keyword_at(tokens, next, "TIMESTAMP") || admin_keyword_at(tokens, next, "TSO")
            {
                return true;
            }
        }
    }
    false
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

fn misc_plain_ident_token(token: &Token) -> bool {
    match token {
        Token::Word(word) => word.quote_style.is_none(),
        Token::Number(value, _) => !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()),
        _ => false,
    }
}

fn misc_parse_lock_tables(
    tokens: &[TokenWithSpan],
    start: usize,
) -> Result<(SealdbStatement, usize), Error> {
    let mut table_locks = Vec::new();
    let mut pos = start;
    loop {
        let (table, after_table) = misc_parse_table_name(tokens, pos)?;
        let mut p = next_non_trivia_token(tokens, after_table);
        if admin_keyword_at(tokens, p, "AS") {
            let alias_start = next_non_trivia_token(tokens, p + 1);
            let (_alias, after_alias) = misc_take_ident(tokens, alias_start);
            p = next_non_trivia_token(tokens, after_alias);
        } else if tokens
            .get(p)
            .is_some_and(|t| misc_plain_ident_token(&t.token))
            && !admin_keyword_at(tokens, p, "READ")
            && !admin_keyword_at(tokens, p, "WRITE")
            && !admin_keyword_at(tokens, p, "LOW_PRIORITY")
        {
            p = next_non_trivia_token(tokens, p + 1);
        }
        let (lock_type, consumed) = if admin_keyword_at(tokens, p, "READ") {
            let next = next_non_trivia_token(tokens, p + 1);
            if admin_keyword_at(tokens, next, "LOCAL") {
                (TableLockType::Read, next + 1)
            } else {
                (TableLockType::Read, p + 1)
            }
        } else if admin_keyword_at(tokens, p, "LOW_PRIORITY") {
            let write_idx = next_non_trivia_token(tokens, p + 1);
            if !admin_keyword_at(tokens, write_idx, "WRITE") {
                return Err(Error::unsupported("LOCK TABLES LOW_PRIORITY without WRITE"));
            }
            (TableLockType::Write, write_idx + 1)
        } else if admin_keyword_at(tokens, p, "WRITE") {
            (TableLockType::Write, p + 1)
        } else {
            return Err(Error::unsupported("LOCK TABLES without READ/WRITE"));
        };
        table_locks.push(TableLockItem { table, lock_type });
        let next = next_non_trivia_token(tokens, consumed);
        if matches!(tokens.get(next).map(|t| &t.token), Some(Token::Comma)) {
            pos = next + 1;
            continue;
        }
        return Ok((
            SealdbStatement::LockTables(LockTablesStmt { table_locks }),
            consumed,
        ));
    }
}

fn misc_parse_resource_group_name(
    tokens: &[TokenWithSpan],
    start: usize,
    allow_if_not_exists: bool,
) -> (String, usize) {
    let mut pos = next_non_trivia_token(tokens, start);
    if admin_keyword_at(tokens, pos, "IF") {
        let after_if = next_non_trivia_token(tokens, pos + 1);
        if allow_if_not_exists && admin_keyword_at(tokens, after_if, "NOT") {
            let after_not = next_non_trivia_token(tokens, after_if + 1);
            if admin_keyword_at(tokens, after_not, "EXISTS") {
                pos = next_non_trivia_token(tokens, after_not + 1);
            }
        } else if admin_keyword_at(tokens, after_if, "EXISTS") {
            pos = next_non_trivia_token(tokens, after_if + 1);
        }
    }
    misc_take_ident(tokens, pos)
}

fn misc_parse_alter_database(
    tokens: &[TokenWithSpan],
    start_after_keyword: usize,
) -> Result<AlterDatabaseStmt, Error> {
    let mut pos = next_non_trivia_token(tokens, start_after_keyword);
    let mut name = String::new();
    if pos < tokens.len()
        && !admin_keyword_at(tokens, pos, "CHARACTER")
        && !admin_keyword_at(tokens, pos, "CHARSET")
        && !admin_keyword_at(tokens, pos, "COLLATE")
        && !admin_keyword_at(tokens, pos, "DEFAULT")
    {
        let (value, after) = misc_take_ident(tokens, pos);
        name = value;
        pos = after;
    }
    let mut charset = None;
    let mut collate = None;
    let mut placement_policy = None;
    let mut tiflash_replica_options = 0usize;
    loop {
        pos = next_non_trivia_token(tokens, pos);
        if pos >= tokens.len() {
            break;
        }
        if admin_keyword_at(tokens, pos, "DEFAULT") {
            pos += 1;
            continue;
        }
        if admin_keyword_at(tokens, pos, "PLACEMENT") {
            let policy_idx = next_non_trivia_token(tokens, pos + 1);
            if !admin_keyword_at(tokens, policy_idx, "POLICY") {
                return Err(Error::unsupported(
                    "ALTER DATABASE PLACEMENT without POLICY",
                ));
            }
            let mut j = next_non_trivia_token(tokens, policy_idx + 1);
            if matches!(tokens.get(j).map(|t| &t.token), Some(Token::Eq)) {
                j = next_non_trivia_token(tokens, j + 1);
            }
            let (value, after) = match tokens.get(j).map(|t| &t.token) {
                Some(Token::SingleQuotedString(value)) | Some(Token::DoubleQuotedString(value)) => {
                    (value.clone(), j + 1)
                }
                _ => misc_take_ident(tokens, j),
            };
            placement_policy = Some(value);
            pos = after;
            continue;
        }
        if admin_keyword_at(tokens, pos, "CHARACTER") {
            let set_idx = next_non_trivia_token(tokens, pos + 1);
            if !admin_keyword_at(tokens, set_idx, "SET") {
                return Err(Error::unsupported("ALTER DATABASE CHARACTER without SET"));
            }
            let mut j = next_non_trivia_token(tokens, set_idx + 1);
            if matches!(tokens.get(j).map(|t| &t.token), Some(Token::Eq)) {
                j = next_non_trivia_token(tokens, j + 1);
            }
            let (value, after) = misc_take_ident(tokens, j);
            charset = Some(value);
            pos = after;
            continue;
        }
        if admin_keyword_at(tokens, pos, "CHARSET") {
            let mut j = next_non_trivia_token(tokens, pos + 1);
            if matches!(tokens.get(j).map(|t| &t.token), Some(Token::Eq)) {
                j = next_non_trivia_token(tokens, j + 1);
            }
            let (value, after) = misc_take_ident(tokens, j);
            charset = Some(value);
            pos = after;
            continue;
        }
        if admin_keyword_at(tokens, pos, "COLLATE") {
            let mut j = next_non_trivia_token(tokens, pos + 1);
            if matches!(tokens.get(j).map(|t| &t.token), Some(Token::Eq)) {
                j = next_non_trivia_token(tokens, j + 1);
            }
            let (value, after) = misc_take_ident(tokens, j);
            collate = Some(value);
            pos = after;
            continue;
        }
        if admin_keyword_at(tokens, pos, "SET") {
            let after_set = next_non_trivia_token(tokens, pos + 1);
            if admin_keyword_at(tokens, after_set, "TIFLASH") {
                let after_tiflash = next_non_trivia_token(tokens, after_set + 1);
                if admin_keyword_at(tokens, after_tiflash, "REPLICA") {
                    tiflash_replica_options += 1;
                    if tiflash_replica_options > 1 {
                        return Err(Error::new(
                            8200,
                            "Unsupported multi schema change for set tiflash replica",
                        ));
                    }
                    let digits_idx = next_non_trivia_token(tokens, after_tiflash + 1);
                    let after_digits = match tokens.get(digits_idx).map(|t| &t.token) {
                        Some(Token::Number(value, _))
                            if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) =>
                        {
                            digits_idx + 1
                        }
                        _ => digits_idx,
                    };
                    let mut j = next_non_trivia_token(tokens, after_digits);
                    if admin_keyword_at(tokens, j, "LOCATION") {
                        let after_location = next_non_trivia_token(tokens, j + 1);
                        if admin_keyword_at(tokens, after_location, "LABELS") {
                            j = next_non_trivia_token(tokens, after_location + 1);
                            loop {
                                let is_string = matches!(
                                    tokens.get(j).map(|t| &t.token),
                                    Some(Token::SingleQuotedString(_))
                                        | Some(Token::DoubleQuotedString(_))
                                );
                                if is_string {
                                    j = next_non_trivia_token(tokens, j + 1);
                                    if matches!(tokens.get(j).map(|t| &t.token), Some(Token::Comma))
                                    {
                                        j = next_non_trivia_token(tokens, j + 1);
                                        continue;
                                    }
                                }
                                break;
                            }
                        }
                    }
                    pos = j;
                    continue;
                }
            }
        }
        return Err(Error::unsupported("ALTER DATABASE option"));
    }
    if charset.is_none() && collate.is_none() && placement_policy.is_none() {
        return Err(Error::unsupported("ALTER DATABASE without options"));
    }
    Ok(AlterDatabaseStmt {
        name,
        charset,
        collate,
        placement_policy,
    })
}

fn misc_try_alter_stats_extended(
    tokens: &[TokenWithSpan],
) -> Result<Option<(SealdbStatement, usize)>, Error> {
    let table_kw = next_non_trivia_token(tokens, 1);
    let mut pos = next_non_trivia_token(tokens, table_kw + 1);
    if admin_keyword_at(tokens, pos, "IF") {
        let after_if = next_non_trivia_token(tokens, pos + 1);
        if admin_keyword_at(tokens, after_if, "EXISTS") {
            pos = next_non_trivia_token(tokens, after_if + 1);
        }
    }
    let (table, after_table) = misc_parse_table_name(tokens, pos)?;
    let mut prev_word: Option<String> = None;
    let mut j = after_table;
    while j < tokens.len() {
        if let Token::Word(word) = &tokens[j].token
            && word.quote_style.is_none()
        {
            let word = word.value.to_ascii_uppercase();
            if word == "STATS_EXTENDED" {
                if prev_word.as_deref() == Some("ADD") {
                    let name_idx = next_non_trivia_token(tokens, j + 1);
                    let (name, after_name) = misc_take_ident(tokens, name_idx);
                    let after_name = next_non_trivia_token(tokens, after_name);
                    if !admin_keyword_at(tokens, after_name, "correlation") {
                        return Ok(None);
                    }
                    let mut k = next_non_trivia_token(tokens, after_name + 1);
                    if !matches!(tokens.get(k).map(|t| &t.token), Some(Token::LParen)) {
                        return Ok(None);
                    }
                    k = next_non_trivia_token(tokens, k + 1);
                    let mut columns = Vec::new();
                    loop {
                        let (column, after_column) = misc_take_ident(tokens, k);
                        if column.is_empty() {
                            break;
                        }
                        columns.push(column);
                        let next = next_non_trivia_token(tokens, after_column);
                        if matches!(tokens.get(next).map(|t| &t.token), Some(Token::Comma)) {
                            k = next_non_trivia_token(tokens, next + 1);
                            continue;
                        }
                        k = next;
                        break;
                    }
                    if !matches!(tokens.get(k).map(|t| &t.token), Some(Token::RParen)) {
                        return Ok(None);
                    }
                    return Ok(Some((
                        SealdbStatement::AddStatsExtended(AddStatsExtendedStmt {
                            table,
                            name,
                            columns,
                        }),
                        tokens.len(),
                    )));
                }
                if prev_word.as_deref() == Some("DROP") {
                    let name_idx = next_non_trivia_token(tokens, j + 1);
                    let (name, _) = misc_take_ident(tokens, name_idx);
                    return Ok(Some((
                        SealdbStatement::DropStatsExtended(DropStatsExtendedStmt { table, name }),
                        tokens.len(),
                    )));
                }
                return Ok(None);
            }
            prev_word = Some(word);
        }
        j += 1;
    }
    Ok(None)
}

fn misc_parse_plan_replayer(
    sql: &str,
    tokens: &[TokenWithSpan],
    stmt_end_offset: usize,
) -> Result<(SealdbStatement, usize), Error> {
    let replayer_idx = next_non_trivia_token(tokens, 1);
    let mut pos = next_non_trivia_token(tokens, replayer_idx + 1);
    if admin_keyword_at(tokens, pos, "LOAD") {
        let string_idx = next_non_trivia_token(tokens, pos + 1);
        let (file, after) = misc_take_string_literal(tokens, string_idx)?;
        return Ok((
            SealdbStatement::PlanReplayer(PlanReplayerStmt {
                load: true,
                capture: false,
                remove: false,
                analyze: false,
                file,
                sql_digest: String::new(),
                plan_digest: String::new(),
                stmt_sql: String::new(),
            }),
            after,
        ));
    }
    if admin_keyword_at(tokens, pos, "CAPTURE") {
        pos = next_non_trivia_token(tokens, pos + 1);
        let mut remove = false;
        if admin_keyword_at(tokens, pos, "REMOVE") {
            remove = true;
            pos = next_non_trivia_token(tokens, pos + 1);
        }
        let (sql_digest, after_sql) = misc_take_string_literal(tokens, pos)?;
        let plan_idx = next_non_trivia_token(tokens, after_sql);
        let (plan_digest, after_plan) = misc_take_string_literal(tokens, plan_idx)?;
        return Ok((
            SealdbStatement::PlanReplayer(PlanReplayerStmt {
                load: false,
                capture: true,
                remove,
                analyze: false,
                file: String::new(),
                sql_digest,
                plan_digest,
                stmt_sql: String::new(),
            }),
            after_plan,
        ));
    }
    let mut analyze = false;
    let mut consumed_end = replayer_idx + 1;
    pos = next_non_trivia_token(tokens, consumed_end);
    if admin_keyword_at(tokens, pos, "DUMP") {
        consumed_end = pos + 1;
        pos = next_non_trivia_token(tokens, consumed_end);
    }
    if admin_keyword_at(tokens, pos, "EXPLAIN") {
        consumed_end = pos + 1;
        pos = next_non_trivia_token(tokens, consumed_end);
    }
    if admin_keyword_at(tokens, pos, "ANALYZE") {
        analyze = true;
        consumed_end = pos + 1;
        pos = next_non_trivia_token(tokens, consumed_end);
    }
    if let Some(file) = match tokens.get(pos).map(|t| &t.token) {
        Some(Token::SingleQuotedString(value)) | Some(Token::DoubleQuotedString(value)) => {
            Some(value.clone())
        }
        _ => None,
    } {
        return Ok((
            SealdbStatement::PlanReplayer(PlanReplayerStmt {
                load: false,
                capture: false,
                remove: false,
                analyze,
                file,
                sql_digest: String::new(),
                plan_digest: String::new(),
                stmt_sql: String::new(),
            }),
            pos + 1,
        ));
    }
    let stmt_sql = if consumed_end >= 1 && consumed_end - 1 < tokens.len() {
        misc_source_after_token(sql, &tokens[consumed_end - 1], stmt_end_offset)
    } else {
        String::new()
    };
    Ok((
        SealdbStatement::PlanReplayer(PlanReplayerStmt {
            load: false,
            capture: false,
            remove: false,
            analyze,
            file: String::new(),
            sql_digest: String::new(),
            plan_digest: String::new(),
            stmt_sql,
        }),
        tokens.len(),
    ))
}

fn misc_parse_change(tokens: &[TokenWithSpan]) -> Result<(SealdbStatement, usize), Error> {
    let mut pos = next_non_trivia_token(tokens, 1);
    let (node_type, after_type) = misc_take_ident(tokens, pos);
    if node_type.is_empty() {
        return Err(Error::unsupported("CHANGE without node type"));
    }
    pos = next_non_trivia_token(tokens, after_type);
    if !admin_keyword_at(tokens, pos, "TO") {
        return Err(Error::unsupported("CHANGE without TO"));
    }
    pos = next_non_trivia_token(tokens, pos + 1);
    if !admin_keyword_at(tokens, pos, "NODE_STATE") {
        return Err(Error::unsupported("CHANGE without NODE_STATE"));
    }
    pos = next_non_trivia_token(tokens, pos + 1);
    if matches!(tokens.get(pos).map(|t| &t.token), Some(Token::Eq)) {
        pos = next_non_trivia_token(tokens, pos + 1);
    }
    let (state, after_state) = misc_take_ident(tokens, pos);
    pos = next_non_trivia_token(tokens, after_state);
    if !admin_keyword_at(tokens, pos, "FOR") {
        return Err(Error::unsupported("CHANGE without FOR NODE_ID"));
    }
    pos = next_non_trivia_token(tokens, pos + 1);
    if !admin_keyword_at(tokens, pos, "NODE_ID") {
        return Err(Error::unsupported("CHANGE without NODE_ID"));
    }
    pos = next_non_trivia_token(tokens, pos + 1);
    let (node_id, after_id) = misc_take_ident(tokens, pos);
    Ok((
        SealdbStatement::Change(ChangeStmt {
            node_type,
            state,
            node_id,
        }),
        after_id,
    ))
}

fn misc_parse_alter_instance(
    tokens: &[TokenWithSpan],
    after_instance: usize,
) -> Result<(SealdbStatement, usize), Error> {
    let mut reload_tls = false;
    let mut no_rollback_on_error = false;
    let mut consumed = after_instance + 1;
    loop {
        let cur = next_non_trivia_token(tokens, consumed);
        if cur >= tokens.len() {
            break;
        }
        if admin_keyword_at(tokens, cur, "RELOAD") {
            let tls = next_non_trivia_token(tokens, cur + 1);
            if !admin_keyword_at(tokens, tls, "TLS") {
                return Err(Error::unsupported("ALTER INSTANCE RELOAD without TLS"));
            }
            reload_tls = true;
            consumed = tls + 1;
            continue;
        }
        if admin_keyword_at(tokens, cur, "NO") {
            let rollback = next_non_trivia_token(tokens, cur + 1);
            if !admin_keyword_at(tokens, rollback, "ROLLBACK") {
                return Err(Error::unsupported("ALTER INSTANCE NO without ROLLBACK"));
            }
            let on = next_non_trivia_token(tokens, rollback + 1);
            if !admin_keyword_at(tokens, on, "ON") {
                return Err(Error::unsupported("ALTER INSTANCE NO ROLLBACK without ON"));
            }
            let error = next_non_trivia_token(tokens, on + 1);
            if !admin_keyword_at(tokens, error, "ERROR") {
                return Err(Error::unsupported(
                    "ALTER INSTANCE NO ROLLBACK ON without ERROR",
                ));
            }
            no_rollback_on_error = true;
            consumed = error + 1;
            continue;
        }
        break;
    }
    if !reload_tls {
        return Err(Error::unsupported("ALTER INSTANCE without RELOAD TLS"));
    }
    Ok((
        SealdbStatement::AlterInstance(AlterInstanceStmt {
            reload_tls,
            no_rollback_on_error,
        }),
        consumed,
    ))
}

fn misc_parse_set_password(tokens: &[TokenWithSpan]) -> Result<(SealdbStatement, usize), Error> {
    let password_kw = next_non_trivia_token(tokens, 1);
    let mut pos = next_non_trivia_token(tokens, password_kw + 1);
    let mut user = None;
    if admin_keyword_at(tokens, pos, "FOR") {
        let identity_start = next_non_trivia_token(tokens, pos + 1);
        let (ident, after_ident) = match parse_grant_user_identity_tokens(tokens, identity_start)? {
            Some((identity, end)) => (Some(identity), end),
            None => return Err(Error::new(ERR_PARSE_ERROR, "missing user")),
        };
        user = ident;
        pos = after_ident;
    }
    let eq_idx = next_non_trivia_token(tokens, pos);
    if !matches!(tokens.get(eq_idx).map(|t| &t.token), Some(Token::Eq)) {
        return Err(Error::unsupported("SET PASSWORD without ="));
    }
    let value_idx = next_non_trivia_token(tokens, eq_idx + 1);
    let (password, consumed) = misc_take_ident(tokens, value_idx);
    Ok((
        SealdbStatement::SetPwd(SetPwdStmt { user, password }),
        consumed,
    ))
}

fn misc_dispatch(
    sql: &str,
    tokens: &[TokenWithSpan],
    stmt_start_offset: usize,
    stmt_end_offset: usize,
) -> Result<Option<(SealdbStatement, usize)>, Error> {
    let after1 = next_non_trivia_token(tokens, 1);
    if admin_keyword_at(tokens, 0, "DO") {
        let expr_sql = misc_source_after_token(sql, &tokens[0], stmt_end_offset);
        if expr_sql.is_empty() {
            return Err(Error::unsupported("DO without expressions"));
        }
        let exprs = super::lower::lower_do_expressions(&expr_sql)?;
        return Ok(Some((SealdbStatement::Do(DoStmt { exprs }), tokens.len())));
    }
    if admin_keyword_at(tokens, 0, "SHUTDOWN") {
        return Ok(Some((SealdbStatement::Shutdown(ShutdownStmt), 1)));
    }
    if admin_keyword_at(tokens, 0, "TRACE") {
        let mut consumed_end = 1usize;
        let mut format = "row".to_string();
        let mut trace_plan = false;
        let mut target = String::new();
        let mut pos = next_non_trivia_token(tokens, consumed_end);
        if admin_keyword_at(tokens, pos, "PLAN") {
            trace_plan = true;
            consumed_end = pos + 1;
            pos = next_non_trivia_token(tokens, consumed_end);
            if admin_keyword_at(tokens, pos, "TARGET") {
                consumed_end = pos + 1;
                pos = next_non_trivia_token(tokens, consumed_end);
                if matches!(tokens.get(pos).map(|t| &t.token), Some(Token::Eq)) {
                    consumed_end = pos + 1;
                    pos = next_non_trivia_token(tokens, consumed_end);
                }
                let (value, after) = misc_take_ident(tokens, pos);
                target = value;
                if after > pos {
                    consumed_end = after;
                }
            }
            pos = next_non_trivia_token(tokens, consumed_end);
        }
        if admin_keyword_at(tokens, pos, "FORMAT") {
            consumed_end = pos + 1;
            pos = next_non_trivia_token(tokens, consumed_end);
            if matches!(tokens.get(pos).map(|t| &t.token), Some(Token::Eq)) {
                consumed_end = pos + 1;
                pos = next_non_trivia_token(tokens, consumed_end);
            }
            let (value, after) = misc_take_ident(tokens, pos);
            format = value;
            if after > pos {
                consumed_end = after;
            }
        }
        let stmt_sql = misc_source_after_token(
            sql,
            &tokens[consumed_end.saturating_sub(1).min(tokens.len() - 1)],
            stmt_end_offset,
        );
        if stmt_sql.is_empty() {
            return Err(Error::unsupported("TRACE without statement"));
        }
        return Ok(Some((
            SealdbStatement::Trace(TraceStmt {
                format,
                trace_plan,
                target,
                stmt_sql,
            }),
            tokens.len(),
        )));
    }
    if admin_keyword_at(tokens, 0, "PLAN") {
        if admin_keyword_at(tokens, after1, "REPLAYER") {
            let (statement, consumed) = misc_parse_plan_replayer(sql, tokens, stmt_end_offset)?;
            return Ok(Some((statement, consumed)));
        }
        return Ok(None);
    }
    if admin_keyword_at(tokens, 0, "BACKUP") || admin_keyword_at(tokens, 0, "RESTORE") {
        let raw_sql = misc_raw_source(sql, stmt_start_offset, stmt_end_offset);
        return Ok(Some((
            SealdbStatement::BRIE(BRIEStmt { raw_sql }),
            tokens.len(),
        )));
    }
    if admin_keyword_at(tokens, 0, "IMPORT") {
        if !admin_keyword_at(tokens, after1, "INTO") {
            return Ok(None);
        }
        let raw_sql = misc_raw_source(sql, stmt_start_offset, stmt_end_offset);
        return Ok(Some((
            SealdbStatement::ImportInto(ImportIntoStmt { raw_sql }),
            tokens.len(),
        )));
    }
    if admin_keyword_at(tokens, 0, "SPLIT") {
        let raw_sql = misc_raw_source(sql, stmt_start_offset, stmt_end_offset);
        return Ok(Some((
            SealdbStatement::SplitRegion(SplitRegionStmt { raw_sql }),
            tokens.len(),
        )));
    }
    if admin_keyword_at(tokens, 0, "DISTRIBUTE") {
        let raw_sql = misc_raw_source(sql, stmt_start_offset, stmt_end_offset);
        return Ok(Some((
            SealdbStatement::DistributeTable(DistributeTableStmt { raw_sql }),
            tokens.len(),
        )));
    }
    if admin_keyword_at(tokens, 0, "RECOMMEND") {
        if !admin_keyword_at(tokens, after1, "INDEX") {
            return Ok(None);
        }
        let raw_sql = misc_raw_source(sql, stmt_start_offset, stmt_end_offset);
        return Ok(Some((
            SealdbStatement::RecommendIndex(RecommendIndexStmt { raw_sql }),
            tokens.len(),
        )));
    }
    if admin_keyword_at(tokens, 0, "CALIBRATE") {
        if !admin_keyword_at(tokens, after1, "RESOURCE") {
            return Ok(None);
        }
        let raw_sql = misc_raw_source(sql, stmt_start_offset, stmt_end_offset);
        return Ok(Some((
            SealdbStatement::CalibrateResource(CalibrateResourceStmt { raw_sql }),
            tokens.len(),
        )));
    }
    if admin_keyword_at(tokens, 0, "FLASHBACK") {
        let raw_sql = misc_raw_source(sql, stmt_start_offset, stmt_end_offset);
        let statement = if misc_flashback_to_version(tokens) {
            SealdbStatement::FlashBackToTimestamp(FlashBackToTimestampStmt { raw_sql })
        } else if admin_keyword_at(tokens, after1, "DATABASE")
            || admin_keyword_at(tokens, after1, "SCHEMA")
        {
            SealdbStatement::FlashBackDatabase(FlashBackDatabaseStmt { raw_sql })
        } else {
            SealdbStatement::FlashBackTable(FlashBackTableStmt { raw_sql })
        };
        return Ok(Some((statement, tokens.len())));
    }
    if admin_keyword_at(tokens, 0, "RECOVER") {
        if !admin_keyword_at(tokens, after1, "TABLE") {
            return Ok(None);
        }
        let raw_sql = misc_raw_source(sql, stmt_start_offset, stmt_end_offset);
        return Ok(Some((
            SealdbStatement::RecoverTable(RecoverTableStmt { raw_sql }),
            tokens.len(),
        )));
    }
    if admin_keyword_at(tokens, 0, "QUERY") {
        if !admin_keyword_at(tokens, after1, "WATCH") {
            return Ok(None);
        }
        let raw_sql = misc_raw_source(sql, stmt_start_offset, stmt_end_offset);
        let after_watch = next_non_trivia_token(tokens, after1 + 1);
        let statement = if admin_keyword_at(tokens, after_watch, "REMOVE") {
            SealdbStatement::DropQueryWatch(DropQueryWatchStmt { raw_sql })
        } else {
            SealdbStatement::AddQueryWatch(AddQueryWatchStmt { raw_sql })
        };
        return Ok(Some((statement, tokens.len())));
    }
    if admin_keyword_at(tokens, 0, "BINLOG") {
        let pos = next_non_trivia_token(tokens, 1);
        let (payload, consumed) = misc_take_ident(tokens, pos);
        return Ok(Some((
            SealdbStatement::Binlog(BinlogStmt { payload }),
            consumed,
        )));
    }
    if admin_keyword_at(tokens, 0, "CHANGE") {
        if admin_keyword_at(tokens, after1, "PUMP") || admin_keyword_at(tokens, after1, "DRAINER") {
            let (statement, consumed) = misc_parse_change(tokens)?;
            return Ok(Some((statement, consumed)));
        }
        return Ok(None);
    }
    if admin_keyword_at(tokens, 0, "LOAD") {
        if !admin_keyword_at(tokens, after1, "STATS") {
            return Ok(None);
        }
        let string_idx = next_non_trivia_token(tokens, after1 + 1);
        let is_string = matches!(
            tokens.get(string_idx).map(|t| &t.token),
            Some(Token::SingleQuotedString(_)) | Some(Token::DoubleQuotedString(_))
        );
        if !is_string {
            let pos = tokens
                .get(string_idx)
                .and_then(|t| location_byte_offset(sql, t.span.start))
                .unwrap_or_else(|| sql.len().saturating_sub(1));
            return Err(tidb_syntax_error_at(sql, pos));
        }
        let (path, consumed) = misc_take_string_literal(tokens, string_idx)?;
        return Ok(Some((
            SealdbStatement::LoadStats(LoadStatsStmt { path }),
            consumed,
        )));
    }
    if admin_keyword_at(tokens, 0, "LOCK") {
        if admin_keyword_at(tokens, after1, "STATS") {
            let (tables, consumed) = misc_parse_table_name_list(tokens, after1 + 1)?;
            return Ok(Some((
                SealdbStatement::LockStats(LockStatsStmt { tables }),
                consumed,
            )));
        }
        if admin_keyword_at(tokens, after1, "TABLES") || admin_keyword_at(tokens, after1, "TABLE") {
            let (statement, consumed) = misc_parse_lock_tables(tokens, after1 + 1)?;
            return Ok(Some((statement, consumed)));
        }
        return Ok(None);
    }
    if admin_keyword_at(tokens, 0, "UNLOCK") {
        if admin_keyword_at(tokens, after1, "STATS") {
            let (tables, consumed) = misc_parse_table_name_list(tokens, after1 + 1)?;
            return Ok(Some((
                SealdbStatement::UnlockStats(UnlockStatsStmt { tables }),
                consumed,
            )));
        }
        if admin_keyword_at(tokens, after1, "TABLES") || admin_keyword_at(tokens, after1, "TABLE") {
            return Ok(Some((
                SealdbStatement::CleanupTableLock(CleanupTableLockStmt { tables: Vec::new() }),
                after1 + 1,
            )));
        }
        return Ok(None);
    }
    if admin_keyword_at(tokens, 0, "OPTIMIZE") {
        let mut pos = next_non_trivia_token(tokens, 1);
        if admin_keyword_at(tokens, pos, "NO_WRITE_TO_BINLOG")
            || admin_keyword_at(tokens, pos, "LOCAL")
        {
            pos = next_non_trivia_token(tokens, pos + 1);
        }
        if !admin_keyword_at(tokens, pos, "TABLE") {
            return Err(Error::unsupported("OPTIMIZE without TABLE"));
        }
        let (tables, consumed) = misc_parse_table_name_list(tokens, pos + 1)?;
        return Ok(Some((
            SealdbStatement::OptimizeTable(OptimizeTableStmt { tables }),
            consumed,
        )));
    }
    if admin_keyword_at(tokens, 0, "REPAIR") {
        let mut pos = next_non_trivia_token(tokens, 1);
        if admin_keyword_at(tokens, pos, "NO_WRITE_TO_BINLOG")
            || admin_keyword_at(tokens, pos, "LOCAL")
        {
            pos = next_non_trivia_token(tokens, pos + 1);
        }
        if !admin_keyword_at(tokens, pos, "TABLE") {
            return Err(Error::unsupported("REPAIR without TABLE"));
        }
        let (tables, consumed) = misc_parse_table_name_list(tokens, pos + 1)?;
        return Ok(Some((
            SealdbStatement::RepairTable(RepairTableStmt { tables }),
            consumed,
        )));
    }
    if admin_keyword_at(tokens, 0, "ADMIN") {
        if admin_keyword_at(tokens, after1, "CLEANUP") {
            let table_idx = next_non_trivia_token(tokens, after1 + 1);
            if !admin_keyword_at(tokens, table_idx, "TABLE") {
                return Err(Error::unsupported("ADMIN CLEANUP without TABLE"));
            }
            let lock_idx = next_non_trivia_token(tokens, table_idx + 1);
            if !admin_keyword_at(tokens, lock_idx, "LOCK") {
                return Err(Error::unsupported("ADMIN CLEANUP TABLE without LOCK"));
            }
            let (tables, consumed) = misc_parse_table_name_list(tokens, lock_idx + 1)?;
            return Ok(Some((
                SealdbStatement::CleanupTableLock(CleanupTableLockStmt { tables }),
                consumed,
            )));
        }
        if admin_keyword_at(tokens, after1, "RELOAD") {
            let after_reload = next_non_trivia_token(tokens, after1 + 1);
            if admin_keyword_at(tokens, after_reload, "STATS_EXTENDED") {
                return Ok(Some((
                    SealdbStatement::AdminReloadStatsExtended(AdminReloadStatsExtendedStmt),
                    after_reload + 1,
                )));
            }
        }
        return Ok(None);
    }
    if admin_keyword_at(tokens, 0, "ALTER") {
        if admin_keyword_at(tokens, after1, "TABLE") {
            if let Some((statement, consumed)) = misc_try_alter_stats_extended(tokens)? {
                return Ok(Some((statement, consumed)));
            }
            if misc_statement_has_word(tokens, "COMPACT") {
                let raw_sql = misc_raw_source(sql, stmt_start_offset, stmt_end_offset);
                let (table, _) = misc_parse_table_name(tokens, after1 + 1)?;
                let partitions = compact_partition_names(&raw_sql);
                return Ok(Some((
                    SealdbStatement::CompactTable(CompactTableStmt {
                        table,
                        partitions,
                        raw_sql,
                    }),
                    tokens.len(),
                )));
            }
            return Ok(None);
        }
        if admin_keyword_at(tokens, after1, "RESOURCE") {
            let group_idx = next_non_trivia_token(tokens, after1 + 1);
            if admin_keyword_at(tokens, group_idx, "GROUP") {
                let raw_sql = misc_raw_source(sql, stmt_start_offset, stmt_end_offset);
                let (name, _) = misc_parse_resource_group_name(tokens, group_idx + 1, false);
                return Ok(Some((
                    SealdbStatement::AlterResourceGroup(AlterResourceGroupStmt { name, raw_sql }),
                    tokens.len(),
                )));
            }
            return Ok(None);
        }
        if admin_keyword_at(tokens, after1, "PLACEMENT") {
            let policy_idx = next_non_trivia_token(tokens, after1 + 1);
            if admin_keyword_at(tokens, policy_idx, "POLICY") {
                let raw_sql = misc_raw_source(sql, stmt_start_offset, stmt_end_offset);
                return Ok(Some((
                    SealdbStatement::AlterPlacementPolicy(AlterPlacementPolicyStmt { raw_sql }),
                    tokens.len(),
                )));
            }
            return Ok(None);
        }
        if admin_keyword_at(tokens, after1, "DATABASE")
            || admin_keyword_at(tokens, after1, "SCHEMA")
        {
            let statement = misc_parse_alter_database(tokens, after1 + 1)?;
            return Ok(Some((
                SealdbStatement::AlterDatabase(statement),
                tokens.len(),
            )));
        }
        if admin_keyword_at(tokens, after1, "INSTANCE") {
            let (statement, consumed) = misc_parse_alter_instance(tokens, after1)?;
            return Ok(Some((statement, consumed)));
        }
        return Ok(None);
    }
    if admin_keyword_at(tokens, 0, "SET") {
        let character_idx = next_non_trivia_token(tokens, 1);
        if admin_keyword_at(tokens, character_idx, "CHARACTER") {
            let set_idx = next_non_trivia_token(tokens, character_idx + 1);
            if admin_keyword_at(tokens, set_idx, "SET") {
                let value_idx = next_non_trivia_token(tokens, set_idx + 1);
                let (value, consumed) = misc_take_ident(tokens, value_idx);
                if consumed > value_idx {
                    return Ok(Some((
                        SealdbStatement::SetCharacterSet(SetCharacterSetStmt { charset: value }),
                        consumed,
                    )));
                }
            }
        }
        if admin_keyword_at(tokens, after1, "PASSWORD") {
            let (statement, consumed) = misc_parse_set_password(tokens)?;
            return Ok(Some((statement, consumed)));
        }
        if admin_keyword_at(tokens, after1, "RESOURCE") {
            let group_idx = next_non_trivia_token(tokens, after1 + 1);
            if admin_keyword_at(tokens, group_idx, "GROUP") {
                let raw_sql = misc_raw_source(sql, stmt_start_offset, stmt_end_offset);
                return Ok(Some((
                    SealdbStatement::SetResourceGroup(SetResourceGroupStmt { raw_sql }),
                    tokens.len(),
                )));
            }
        }
        return Ok(None);
    }
    if admin_keyword_at(tokens, 0, "CREATE") {
        if admin_keyword_at(tokens, after1, "RESOURCE") {
            let group_idx = next_non_trivia_token(tokens, after1 + 1);
            if admin_keyword_at(tokens, group_idx, "GROUP") {
                let raw_sql = misc_raw_source(sql, stmt_start_offset, stmt_end_offset);
                let (name, _) = misc_parse_resource_group_name(tokens, group_idx + 1, true);
                return Ok(Some((
                    SealdbStatement::CreateResourceGroup(CreateResourceGroupStmt { name, raw_sql }),
                    tokens.len(),
                )));
            }
            return Ok(None);
        }
        if admin_keyword_at(tokens, after1, "PLACEMENT") {
            let policy_idx = next_non_trivia_token(tokens, after1 + 1);
            if admin_keyword_at(tokens, policy_idx, "POLICY") {
                let raw_sql = misc_raw_source(sql, stmt_start_offset, stmt_end_offset);
                return Ok(Some((
                    SealdbStatement::CreatePlacementPolicy(CreatePlacementPolicyStmt { raw_sql }),
                    tokens.len(),
                )));
            }
        }
        return Ok(None);
    }
    if admin_keyword_at(tokens, 0, "DROP") {
        if admin_keyword_at(tokens, after1, "STATS")
            || admin_keyword_at(tokens, after1, "STATISTICS")
        {
            let (tables, consumed) = misc_parse_table_name_list(tokens, after1 + 1)?;
            return Ok(Some((
                SealdbStatement::DropStats(DropStatsStmt { tables }),
                consumed,
            )));
        }
        if admin_keyword_at(tokens, after1, "PLACEMENT") {
            let policy_idx = next_non_trivia_token(tokens, after1 + 1);
            if admin_keyword_at(tokens, policy_idx, "POLICY") {
                let raw_sql = misc_raw_source(sql, stmt_start_offset, stmt_end_offset);
                return Ok(Some((
                    SealdbStatement::DropPlacementPolicy(DropPlacementPolicyStmt { raw_sql }),
                    tokens.len(),
                )));
            }
        }
        if admin_keyword_at(tokens, after1, "RESOURCE") {
            let group_idx = next_non_trivia_token(tokens, after1 + 1);
            if admin_keyword_at(tokens, group_idx, "GROUP") {
                let raw_sql = misc_raw_source(sql, stmt_start_offset, stmt_end_offset);
                let mut pos = group_idx + 1;
                let mut if_exists = false;
                let if_idx = next_non_trivia_token(tokens, pos);
                if admin_keyword_at(tokens, if_idx, "IF") {
                    let after_if = next_non_trivia_token(tokens, if_idx + 1);
                    if admin_keyword_at(tokens, after_if, "EXISTS") {
                        if_exists = true;
                        pos = after_if + 1;
                    }
                }
                let (name, _) = misc_parse_resource_group_name(tokens, pos, false);
                return Ok(Some((
                    SealdbStatement::DropResourceGroup(DropResourceGroupStmt {
                        name,
                        if_exists,
                        raw_sql,
                    }),
                    tokens.len(),
                )));
            }
        }
        return Ok(None);
    }
    Ok(None)
}
pub(crate) type AnalyzeTableExtra = (
    Vec<String>,
    Vec<String>,
    Vec<String>,
    Option<u64>,
    Option<u64>,
);
pub(crate) type AnalyzeTableExtras = Vec<Option<AnalyzeTableExtra>>;

fn ident_token_value(token: &Token) -> Option<String> {
    match token {
        Token::Word(word) => Some(word.value.clone()),
        Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => Some(value.clone()),
        Token::Number(value, _) if value.bytes().all(|b| b.is_ascii_digit()) => Some(value.clone()),
        _ => None,
    }
}

/// Parse one `[catalog.][schema.]table` name, returning the final component
/// (the form `AnalyzeTableStmt.tables` stores) and the token index after it.
fn parse_analyze_table_name(tokens: &[TokenWithSpan], start: usize) -> Option<(String, usize)> {
    let mut value = ident_token_value(&tokens.get(start)?.token)?;
    let mut end = start + 1;
    loop {
        let dot = next_non_trivia_token(tokens, end);
        if !matches!(tokens.get(dot).map(|t| &t.token), Some(Token::Period)) {
            return Some((value, end));
        }
        let part = next_non_trivia_token(tokens, dot + 1);
        let Some(next_value) = tokens
            .get(part)
            .and_then(|token| ident_token_value(&token.token))
        else {
            return Some((value, end));
        };
        value = next_value;
        end = part + 1;
    }
}

/// Read a comma-separated identifier list (`PARTITION p0, p1` / `INDEX i` /
/// `COLUMNS c`). Returns the decoded names, the first/last name token indices,
/// and the next non-trivia token index.
fn parse_analyze_name_list(
    tokens: &[TokenWithSpan],
    start: usize,
) -> (Vec<String>, Option<usize>, Option<usize>, usize) {
    let mut names = Vec::new();
    let mut first = None;
    let mut last = None;
    let mut pos = next_non_trivia_token(tokens, start);
    while let Some(name) = tokens
        .get(pos)
        .and_then(|token| ident_token_value(&token.token))
    {
        names.push(name);
        if first.is_none() {
            first = Some(pos);
        }
        last = Some(pos);
        let next = next_non_trivia_token(tokens, pos + 1);
        if matches!(tokens.get(next).map(|t| &t.token), Some(Token::Comma)) {
            pos = next_non_trivia_token(tokens, next + 1);
            if tokens
                .get(pos)
                .and_then(|token| ident_token_value(&token.token))
                .is_none()
            {
                return (names, first, last, pos);
            }
            continue;
        }
        return (names, first, last, next);
    }
    (names, first, last, pos)
}

/// Parse TiDB `WITH [n] BUCKETS/TOPN [, [n] BUCKETS/TOPN …]` options.
/// Returns `(next_token, buckets, topn)`, or `None` when the option list is
/// malformed (leaving the tokens for sqlparser to reject).
fn parse_analyze_with_options(
    tokens: &[TokenWithSpan],
    with_token: usize,
) -> Option<(usize, Option<u64>, Option<u64>)> {
    let mut buckets = None;
    let mut topn = None;
    let mut pos = next_non_trivia_token(tokens, with_token + 1);
    loop {
        let count_text = match tokens.get(pos).map(|t| &t.token) {
            Some(Token::Number(value, _)) if value.bytes().all(|b| b.is_ascii_digit()) => value,
            _ => return None,
        };
        let count = count_text.parse::<u64>().ok()?;
        let keyword = next_non_trivia_token(tokens, pos + 1);
        if tokens
            .get(keyword)
            .is_some_and(|t| token_is_unquoted_word(&t.token, "BUCKETS"))
        {
            buckets = Some(count);
        } else if tokens
            .get(keyword)
            .is_some_and(|t| token_is_unquoted_word(&t.token, "TOPN"))
        {
            topn = Some(count);
        } else {
            return None;
        }
        let next = next_non_trivia_token(tokens, keyword + 1);
        if matches!(tokens.get(next).map(|t| &t.token), Some(Token::Comma)) {
            pos = next_non_trivia_token(tokens, next + 1);
            continue;
        }
        return Some((next, buckets, topn));
    }
}

/// Rewrite one `ANALYZE TABLE …` statement slice into the sqlparser-accepted
/// `ANALYZE TABLE [first_table] [PARTITION (…)]` form and collect the TiDB-only
/// options. Returns `None` when the slice is not a statement-initial ANALYZE.
fn normalize_analyze_statement_tokens(
    tokens: &[TokenWithSpan],
) -> Option<(Vec<TokenWithSpan>, Option<AnalyzeTableExtra>, bool)> {
    if !tokens
        .first()
        .is_some_and(|t| token_is_unquoted_word(&t.token, "ANALYZE"))
    {
        return None;
    }
    let after = next_non_trivia_token(tokens, 1);
    let incremental = tokens
        .get(after)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "INCREMENTAL"));
    let table_pos = if incremental {
        next_non_trivia_token(tokens, after + 1)
    } else {
        after
    };
    if !tokens
        .get(table_pos)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "TABLE"))
    {
        if !incremental {
            return None;
        }
        // Strip INCREMENTAL so parsing can continue; lowering rejects the
        // statement with the TiDB v7.5 removed-feature error.
        let mut out = Vec::with_capacity(tokens.len() - 1);
        for (idx, token) in tokens.iter().enumerate() {
            if idx != after {
                out.push(token.clone());
            }
        }
        return Some((out, None, true));
    }

    let first_table_start = next_non_trivia_token(tokens, table_pos + 1);
    let (first_name, first_table_end) = parse_analyze_table_name(tokens, first_table_start)?;
    let mut table_names = vec![first_name];
    let mut table_end = first_table_end;
    let mut next = next_non_trivia_token(tokens, table_end);
    while matches!(tokens.get(next).map(|t| &t.token), Some(Token::Comma)) {
        let name_start = next_non_trivia_token(tokens, next + 1);
        let Some((name, end)) = parse_analyze_table_name(tokens, name_start) else {
            next = name_start;
            break;
        };
        table_names.push(name);
        table_end = end;
        next = next_non_trivia_token(tokens, table_end);
    }

    let mut pos = next;
    let mut partition: Option<(usize, usize, usize)> = None;
    if tokens
        .get(pos)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "PARTITION"))
    {
        let (names, first, last, after_part) = parse_analyze_name_list(tokens, pos + 1);
        if let (Some(first), Some(last)) = (first, last)
            && !names.is_empty()
        {
            partition = Some((pos, first, last));
        }
        pos = after_part;
    }

    let mut indexes = Vec::new();
    if tokens
        .get(pos)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "INDEX"))
    {
        let (names, _, _, after_index) = parse_analyze_name_list(tokens, pos + 1);
        indexes = names;
        pos = after_index;
    }

    let mut columns = None;
    if tokens
        .get(pos)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "ALL"))
    {
        let columns_pos = next_non_trivia_token(tokens, pos + 1);
        if tokens
            .get(columns_pos)
            .is_some_and(|t| token_is_unquoted_word(&t.token, "COLUMNS"))
        {
            columns = Some(Vec::new());
            pos = next_non_trivia_token(tokens, columns_pos + 1);
        }
    } else if tokens
        .get(pos)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "COLUMNS"))
    {
        let (names, _, _, after_columns) = parse_analyze_name_list(tokens, pos + 1);
        columns = Some(names);
        pos = after_columns;
    }

    let mut buckets = None;
    let mut topn = None;
    if tokens
        .get(pos)
        .is_some_and(|t| token_is_unquoted_word(&t.token, "WITH"))
        && let Some((after_with, parsed_buckets, parsed_topn)) =
            parse_analyze_with_options(tokens, pos)
    {
        buckets = parsed_buckets;
        topn = parsed_topn;
        pos = after_with;
    }

    let span = tokens[0].span;
    let mut out = Vec::with_capacity(8 + table_end - first_table_start);
    out.push(tokens[0].clone());
    out.push(space_token(span));
    out.push(tokens[table_pos].clone());
    out.push(space_token(span));
    out.extend_from_slice(&tokens[first_table_start..first_table_end]);
    if let Some((partition_kw, first_name, last_name)) = partition {
        out.push(space_token(span));
        out.extend_from_slice(&tokens[partition_kw..first_name]);
        out.push(TokenWithSpan {
            token: Token::LParen,
            span,
        });
        out.extend_from_slice(&tokens[first_name..=last_name]);
        out.push(TokenWithSpan {
            token: Token::RParen,
            span,
        });
    }
    out.extend_from_slice(&tokens[pos..]);
    let extra = (
        indexes,
        table_names,
        columns.unwrap_or_default(),
        buckets,
        topn,
    );
    Some((out, Some(extra), incremental))
}

/// Normalize statement-initial TiDB `ANALYZE TABLE` extensions on the token
/// stream: keep only the first table + normalized partition list for
/// sqlparser and return per-statement `(indexes, tables, columns, buckets,
/// topn)` extras plus the removed `INCREMENTAL` marker.
fn normalize_analyze_table_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, AnalyzeTableExtras, bool) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut extras = Vec::new();
    let mut incremental = false;
    let mut i = 0usize;
    let mut at_statement_start = true;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            out.push(token.clone());
            at_statement_start = true;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            let end = tokens[i..]
                .iter()
                .position(|t| matches!(t.token, Token::SemiColon))
                .map_or(tokens.len(), |rel| i + rel);
            if let Some((rewritten, extra, removed)) =
                normalize_analyze_statement_tokens(&tokens[i..end])
            {
                out.extend(rewritten);
                if let Some(extra) = extra {
                    extras.push(Some(extra));
                }
                incremental |= removed;
                i = end;
                continue;
            }
        }
        out.push(token.clone());
        i += 1;
    }
    (out, extras, incremental)
}

/// Per-statement `LOAD DATA [LOCAL] INFILE …` extras carried from token
/// normalization to lowering.
pub(crate) struct LoadDataExtra {
    pub local: bool,
    pub path: String,
    pub schema: Option<String>,
    pub table: String,
    pub fields_terminated_by: String,
    pub lines_terminated_by: String,
    pub ignore_lines: u64,
    pub columns: Vec<String>,
}

pub(crate) type LoadDataExtras = Vec<(usize, LoadDataExtra)>;

fn string_token_value(token: &Token) -> Option<String> {
    match token {
        Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => Some(value.clone()),
        _ => None,
    }
}

/// Plain `SHOW TABLES` stub for a consumed statement that sqlparser cannot
/// represent; lowering replaces it using the statement ordinal side-channel.
fn show_tables_placeholder_tokens(span: Span) -> Vec<TokenWithSpan> {
    vec![
        TokenWithSpan {
            token: Token::make_word("SHOW", None),
            span,
        },
        space_token(span),
        TokenWithSpan {
            token: Token::make_word("TABLES", None),
            span,
        },
    ]
}

fn parse_qualified_name_tokens(
    tokens: &[TokenWithSpan],
    start: usize,
) -> Result<(Option<String>, String, usize), Error> {
    let first_pos = next_non_trivia_token(tokens, start);
    let first = tokens
        .get(first_pos)
        .and_then(|token| ident_token_value(&token.token))
        .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "missing sequence name"))?;
    let after_first = next_non_trivia_token(tokens, first_pos + 1);
    if matches!(
        tokens.get(after_first).map(|token| &token.token),
        Some(Token::Period)
    ) {
        let second_pos = next_non_trivia_token(tokens, after_first + 1);
        let second = tokens
            .get(second_pos)
            .and_then(|token| ident_token_value(&token.token))
            .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "missing sequence name"))?;
        Ok((Some(first), second, second_pos + 1))
    } else {
        Ok((None, first, first_pos + 1))
    }
}

fn parse_signed_number_tokens(
    tokens: &[TokenWithSpan],
    start: usize,
) -> Result<(i64, usize), Error> {
    let mut pos = next_non_trivia_token(tokens, start);
    let (negative, has_sign) = match tokens.get(pos).map(|token| &token.token) {
        Some(Token::Minus) => (true, true),
        Some(Token::Plus) => (false, true),
        _ => (false, false),
    };
    if has_sign {
        pos += 1;
    }
    let (raw, next) = match tokens.get(pos).map(|token| &token.token) {
        Some(Token::Number(value, _))
            if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) =>
        {
            (value.as_str(), pos + 1)
        }
        _ => return Err(Error::new(ERR_PARSE_ERROR, "expected sequence number")),
    };
    let mut value: i64 = raw
        .parse()
        .map_err(|_| Error::new(ERR_PARSE_ERROR, format!("invalid sequence number {raw}")))?;
    if negative {
        value = -value;
    }
    Ok((value, next))
}

/// Parse a statement-initial `LOAD DATA [LOCAL] INFILE …` token slice.
/// Returns `None` when the statement is not a MySQL `LOAD DATA INFILE`
/// statement (so it stays on the regular sqlparser path), or the consumed
/// token count and parsed fields.
fn parse_load_data_statement_tokens(
    tokens: &[TokenWithSpan],
) -> Result<Option<(usize, LoadDataExtra)>, Error> {
    if !tokens
        .first()
        .is_some_and(|token| token_is_unquoted_word(&token.token, "LOAD"))
    {
        return Ok(None);
    }
    let after_load = next_non_trivia_token(tokens, 1);
    if !tokens
        .get(after_load)
        .is_some_and(|token| token_is_unquoted_word(&token.token, "DATA"))
    {
        return Ok(None);
    }
    let mut pos = next_non_trivia_token(tokens, after_load + 1);
    let mut local = false;
    if tokens
        .get(pos)
        .is_some_and(|token| token_is_unquoted_word(&token.token, "LOCAL"))
    {
        local = true;
        pos = next_non_trivia_token(tokens, pos + 1);
    }
    if !tokens
        .get(pos)
        .is_some_and(|token| token_is_unquoted_word(&token.token, "INFILE"))
    {
        return Ok(None);
    }
    pos = next_non_trivia_token(tokens, pos + 1);
    let path = tokens
        .get(pos)
        .and_then(|token| string_token_value(&token.token))
        .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "expected string literal"))?;
    pos = next_non_trivia_token(tokens, pos + 1);
    if tokens.get(pos).is_some_and(|token| {
        token_is_unquoted_word(&token.token, "REPLACE")
            || token_is_unquoted_word(&token.token, "IGNORE")
    }) {
        // MVB: accept and ignore REPLACE/IGNORE keyword before INTO.
        pos = next_non_trivia_token(tokens, pos + 1);
    }
    if !tokens
        .get(pos)
        .is_some_and(|token| token_is_unquoted_word(&token.token, "INTO"))
    {
        return Err(Error::new(ERR_PARSE_ERROR, "LOAD DATA missing INTO TABLE"));
    }
    pos = next_non_trivia_token(tokens, pos + 1);
    if !tokens
        .get(pos)
        .is_some_and(|token| token_is_unquoted_word(&token.token, "TABLE"))
    {
        return Err(Error::new(ERR_PARSE_ERROR, "LOAD DATA missing INTO TABLE"));
    }
    pos = next_non_trivia_token(tokens, pos + 1);
    let (schema, table, after_name) = parse_qualified_name_tokens(tokens, pos)?;
    pos = after_name;
    let mut fields_terminated_by = "\t".to_string();
    let mut lines_terminated_by = "\n".to_string();
    let mut ignore_lines = 0u64;
    let mut columns = Vec::new();
    loop {
        let current = next_non_trivia_token(tokens, pos);
        let Some(token) = tokens.get(current).map(|token| &token.token) else {
            pos = current;
            break;
        };
        if token_is_unquoted_word(token, "FIELDS") || token_is_unquoted_word(token, "COLUMNS") {
            let after_kw = next_non_trivia_token(tokens, current + 1);
            if !tokens
                .get(after_kw)
                .is_some_and(|token| token_is_unquoted_word(&token.token, "TERMINATED"))
            {
                return Err(Error::unsupported("LOAD DATA FIELDS option"));
            }
            let after_terminated = next_non_trivia_token(tokens, after_kw + 1);
            if !tokens
                .get(after_terminated)
                .is_some_and(|token| token_is_unquoted_word(&token.token, "BY"))
            {
                return Err(Error::new(
                    ERR_PARSE_ERROR,
                    "LOAD DATA FIELDS TERMINATED BY",
                ));
            }
            let value_pos = next_non_trivia_token(tokens, after_terminated + 1);
            fields_terminated_by = tokens
                .get(value_pos)
                .and_then(|token| string_token_value(&token.token))
                .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "expected string literal"))?;
            pos = value_pos + 1;
            continue;
        }
        if token_is_unquoted_word(token, "LINES") {
            let after_kw = next_non_trivia_token(tokens, current + 1);
            if !tokens
                .get(after_kw)
                .is_some_and(|token| token_is_unquoted_word(&token.token, "TERMINATED"))
            {
                return Err(Error::unsupported("LOAD DATA LINES option"));
            }
            let after_terminated = next_non_trivia_token(tokens, after_kw + 1);
            if !tokens
                .get(after_terminated)
                .is_some_and(|token| token_is_unquoted_word(&token.token, "BY"))
            {
                return Err(Error::new(ERR_PARSE_ERROR, "LOAD DATA LINES TERMINATED BY"));
            }
            let value_pos = next_non_trivia_token(tokens, after_terminated + 1);
            lines_terminated_by = tokens
                .get(value_pos)
                .and_then(|token| string_token_value(&token.token))
                .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "expected string literal"))?;
            pos = value_pos + 1;
            continue;
        }
        if token_is_unquoted_word(token, "IGNORE") {
            let after_ignore = next_non_trivia_token(tokens, current + 1);
            let (count, after_number) = parse_signed_number_tokens(tokens, after_ignore)?;
            if count < 0 {
                return Err(Error::new(ERR_PARSE_ERROR, "IGNORE lines must be >= 0"));
            }
            ignore_lines = count as u64;
            let after_num = next_non_trivia_token(tokens, after_number);
            if tokens.get(after_num).is_some_and(|token| {
                token_is_unquoted_word(&token.token, "LINES")
                    || token_is_unquoted_word(&token.token, "ROWS")
            }) {
                pos = next_non_trivia_token(tokens, after_num + 1);
            } else {
                pos = after_num;
            }
            continue;
        }
        if matches!(token, Token::LParen) {
            let mut next = current + 1;
            loop {
                let at = next_non_trivia_token(tokens, next);
                if matches!(
                    tokens.get(at).map(|token| &token.token),
                    Some(Token::RParen)
                ) {
                    next = at + 1;
                    break;
                }
                let Some(column) = tokens
                    .get(at)
                    .and_then(|token| ident_token_value(&token.token))
                else {
                    return Err(Error::new(ERR_PARSE_ERROR, "LOAD DATA column list"));
                };
                columns.push(column);
                let after = next_non_trivia_token(tokens, at + 1);
                match tokens.get(after).map(|token| &token.token) {
                    Some(Token::Comma) => next = after + 1,
                    Some(Token::RParen) => {
                        next = after + 1;
                        break;
                    }
                    _ => return Err(Error::new(ERR_PARSE_ERROR, "LOAD DATA column list")),
                }
            }
            pos = next;
            continue;
        }
        pos = current;
        break;
    }
    Ok(Some((
        pos,
        LoadDataExtra {
            local,
            path,
            schema,
            table,
            fields_terminated_by,
            lines_terminated_by,
            ignore_lines,
            columns,
        },
    )))
}

/// Normalize statement-initial MySQL `LOAD DATA [LOCAL] INFILE …` statements
/// into plain `SHOW TABLES` stubs on the token stream and return
/// `(statement ordinal, extra)` for each rewritten statement (plus the first
/// error, if any).
fn normalize_load_data_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, LoadDataExtras, Option<Error>) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut extras = Vec::new();
    let mut error = None;
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut stmt_index = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            out.push(token.clone());
            at_statement_start = true;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            let current_index = stmt_index;
            stmt_index += 1;
            let end = tokens[i..]
                .iter()
                .position(|t| matches!(t.token, Token::SemiColon))
                .map_or(tokens.len(), |rel| i + rel);
            match parse_load_data_statement_tokens(&tokens[i..end]) {
                Ok(Some((consumed, extra))) => {
                    if consumed == 0 {
                        out.push(token.clone());
                        i += 1;
                        continue;
                    }
                    let span = tokens[i].span;
                    out.extend(show_tables_placeholder_tokens(span));
                    extras.push((current_index, extra));
                    i += consumed;
                    continue;
                }
                Ok(None) => {}
                Err(err) => {
                    error = Some(err);
                    break;
                }
            }
        }
        out.push(token.clone());
        i += 1;
    }
    if error.is_some() {
        out.extend_from_slice(&tokens[i..]);
    }
    (out, extras, error)
}

/// Per-statement sequence DDL extras carried from token normalization to
/// lowering (sqlparser's MySQL dialect only partially supports SEQUENCE DDL).
pub(crate) enum SequenceDdlExtra {
    ShowCreate {
        schema: Option<String>,
        name: String,
    },
    Create {
        if_not_exists: bool,
        schema: Option<String>,
        name: String,
        options: SequenceOptionSet,
    },
    Drop {
        if_exists: bool,
        sequences: Vec<(Option<String>, String)>,
    },
    Alter {
        if_exists: bool,
        schema: Option<String>,
        name: String,
        options: SequenceOptionSet,
    },
}

pub(crate) type SequenceDdlExtras = Vec<(usize, SequenceDdlExtra)>;

/// Skip an optional `=` token after a sequence option keyword
/// (`INCREMENT = 2`, `COMMENT = 'x'`), as TiDB's grammar does.
fn skip_sequence_eq_tokens(tokens: &[TokenWithSpan], index: usize) -> usize {
    let at = next_non_trivia_token(tokens, index);
    if matches!(tokens.get(at).map(|token| &token.token), Some(Token::Eq)) {
        next_non_trivia_token(tokens, at + 1)
    } else {
        at
    }
}

/// Sequence `COMMENT` accepts an optional `_charset'…'` introducer.
fn parse_sequence_string_tokens(
    tokens: &[TokenWithSpan],
    start: usize,
) -> Result<(String, usize), Error> {
    let at = next_non_trivia_token(tokens, start);
    let value_pos = match tokens.get(at).map(|token| &token.token) {
        Some(Token::Word(word)) if word.quote_style.is_none() && word.value.starts_with('_') => {
            next_non_trivia_token(tokens, at + 1)
        }
        _ => at,
    };
    let value = tokens
        .get(value_pos)
        .and_then(|token| string_token_value(&token.token))
        .ok_or_else(|| Error::new(ERR_PARSE_ERROR, "expected string literal"))?;
    Ok((value, value_pos + 1))
}

fn skip_balanced_parens_tokens(tokens: &[TokenWithSpan], start: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut pos = start;
    while let Some(token) = tokens.get(pos) {
        match token.token {
            Token::LParen => depth += 1,
            Token::RParen => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(pos + 1);
                }
            }
            _ => {}
        }
        pos += 1;
    }
    None
}

/// Lenient parser for the optional `CREATE TABLE`-style option list TiDB
/// accepts after `CREATE SEQUENCE` options (`ENGINE=InnoDB`,
/// `DEFAULT CHARSET=utf8mb4`, …). Returns the end token index only when the
/// rest of the statement is exactly such a list; otherwise `None` so the
/// caller leaves the text for sqlparser to reject.
fn parse_sequence_table_option_tail_tokens(
    tokens: &[TokenWithSpan],
    start: usize,
) -> Option<usize> {
    let mut pos = start;
    let mut consumed = false;
    loop {
        let at = next_non_trivia_token(tokens, pos);
        if at >= tokens.len() {
            return consumed.then_some(at);
        }
        let key = ident_token_value(&tokens[at].token)?;
        let mut after = next_non_trivia_token(tokens, at + 1);
        // `DEFAULT CHARSET=…` / `DEFAULT COLLATE=…`.
        if key.eq_ignore_ascii_case("DEFAULT") {
            consumed = true;
            pos = after;
            continue;
        }
        if matches!(tokens.get(after).map(|token| &token.token), Some(Token::Eq)) {
            after = next_non_trivia_token(tokens, after + 1);
        }
        let value_at = after;
        let Some(value_token) = tokens.get(value_at) else {
            // A dangling option keyword at the end of the statement.
            consumed = true;
            pos = value_at;
            continue;
        };
        let next = if string_token_value(&value_token.token).is_some() {
            value_at + 1
        } else if matches!(value_token.token, Token::LParen) {
            skip_balanced_parens_tokens(tokens, value_at)?
        } else if matches!(
            value_token.token,
            Token::Number(_, _) | Token::Minus | Token::Plus | Token::Period
        ) && let Ok((_, after_number)) = parse_signed_number_tokens(tokens, value_at)
        {
            after_number
        } else if ident_token_value(&value_token.token).is_some() {
            let mut next = value_at + 1;
            loop {
                let dot = next_non_trivia_token(tokens, next);
                if matches!(
                    tokens.get(dot).map(|token| &token.token),
                    Some(Token::Period)
                ) {
                    let part = next_non_trivia_token(tokens, dot + 1);
                    let _ = tokens
                        .get(part)
                        .and_then(|token| ident_token_value(&token.token))?;
                    next = part + 1;
                } else {
                    break;
                }
            }
            next
        } else {
            return None;
        };
        consumed = true;
        pos = next;
    }
}

/// `CREATE|ALTER SEQUENCE` option tail (`INCREMENT [BY] [=] n`,
/// `MINVALUE [=] n`, `MAXVALUE [=] n`, `START [WITH] [=] n`,
/// `CACHE [=] n`, `COMMENT [=] '…'`, `[NO]CYCLE`, `NO CACHE|MINVALUE|MAXVALUE`,
/// `RESTART [WITH n]`).
fn parse_sequence_option_tail_tokens(
    tokens: &[TokenWithSpan],
    start: usize,
    allow_table_options: bool,
) -> Result<(SequenceOptionSet, usize), Error> {
    let mut options = SequenceOptionSet::default();
    let mut pos = start;
    loop {
        let at = next_non_trivia_token(tokens, pos);
        pos = at;
        let Some(token) = tokens.get(at).map(|token| &token.token) else {
            break;
        };
        if token_is_unquoted_word(token, "INCREMENT") {
            let mut next = next_non_trivia_token(tokens, at + 1);
            if tokens
                .get(next)
                .is_some_and(|token| token_is_unquoted_word(&token.token, "BY"))
            {
                next = next_non_trivia_token(tokens, next + 1);
            }
            let next = skip_sequence_eq_tokens(tokens, next);
            let (num, after) = parse_signed_number_tokens(tokens, next)?;
            options.increment = Some(num);
            pos = after;
            continue;
        }
        if token_is_unquoted_word(token, "MINVALUE") {
            let next = skip_sequence_eq_tokens(tokens, at + 1);
            let (num, after) = parse_signed_number_tokens(tokens, next)?;
            options.min_value = Some(num);
            pos = after;
            continue;
        }
        if token_is_unquoted_word(token, "MAXVALUE") {
            let next = skip_sequence_eq_tokens(tokens, at + 1);
            let (num, after) = parse_signed_number_tokens(tokens, next)?;
            options.max_value = Some(num);
            pos = after;
            continue;
        }
        if token_is_unquoted_word(token, "START") {
            let mut next = next_non_trivia_token(tokens, at + 1);
            if tokens
                .get(next)
                .is_some_and(|token| token_is_unquoted_word(&token.token, "WITH"))
            {
                next = next_non_trivia_token(tokens, next + 1);
            }
            let next = skip_sequence_eq_tokens(tokens, next);
            let (num, after) = parse_signed_number_tokens(tokens, next)?;
            options.start = Some(num);
            pos = after;
            continue;
        }
        if token_is_unquoted_word(token, "CACHE") {
            let next = skip_sequence_eq_tokens(tokens, at + 1);
            let (num, after) = parse_signed_number_tokens(tokens, next)?;
            options.cache = Some(num);
            pos = after;
            continue;
        }
        if token_is_unquoted_word(token, "COMMENT") {
            let next = skip_sequence_eq_tokens(tokens, at + 1);
            let (text, after) = parse_sequence_string_tokens(tokens, next)?;
            options.comment = Some(text);
            pos = after;
            continue;
        }
        if token_is_unquoted_word(token, "NOCACHE") {
            options.no_cache = true;
            pos = next_non_trivia_token(tokens, at + 1);
            continue;
        }
        if token_is_unquoted_word(token, "NO") {
            let after_no = next_non_trivia_token(tokens, at + 1);
            if tokens
                .get(after_no)
                .is_some_and(|token| token_is_unquoted_word(&token.token, "MINVALUE"))
            {
                options.no_min = true;
                pos = next_non_trivia_token(tokens, after_no + 1);
                continue;
            }
            if tokens
                .get(after_no)
                .is_some_and(|token| token_is_unquoted_word(&token.token, "MAXVALUE"))
            {
                options.no_max = true;
                pos = next_non_trivia_token(tokens, after_no + 1);
                continue;
            }
            if tokens
                .get(after_no)
                .is_some_and(|token| token_is_unquoted_word(&token.token, "CACHE"))
            {
                options.no_cache = true;
                pos = next_non_trivia_token(tokens, after_no + 1);
                continue;
            }
            if tokens
                .get(after_no)
                .is_some_and(|token| token_is_unquoted_word(&token.token, "CYCLE"))
            {
                options.cycle = Some(false);
                pos = next_non_trivia_token(tokens, after_no + 1);
                continue;
            }
        }
        if token_is_unquoted_word(token, "CYCLE") {
            options.cycle = Some(true);
            pos = next_non_trivia_token(tokens, at + 1);
            continue;
        }
        if token_is_unquoted_word(token, "NOCYCLE") {
            options.cycle = Some(false);
            pos = next_non_trivia_token(tokens, at + 1);
            continue;
        }
        if token_is_unquoted_word(token, "RESTART") {
            let next = next_non_trivia_token(tokens, at + 1);
            options.restart = true;
            if tokens
                .get(next)
                .is_some_and(|token| token_is_unquoted_word(&token.token, "WITH"))
            {
                let after_with = next_non_trivia_token(tokens, next + 1);
                let (num, after) = parse_signed_number_tokens(tokens, after_with)?;
                options.start = Some(num);
                pos = after;
            } else {
                // RESTART alone goes back to the sequence's stored START WITH.
                options.start = None;
                pos = next;
            }
            continue;
        }
        break;
    }
    if allow_table_options && let Some(end) = parse_sequence_table_option_tail_tokens(tokens, pos) {
        // TiDB's `CREATE SEQUENCE` grammar ends with
        // `CreateTableOptionListOpt` and the DDL layer ignores those options.
        pos = end;
    }
    Ok((options, pos))
}

/// Parse a statement-initial `SHOW CREATE SEQUENCE` /
/// `CREATE SEQUENCE` / `DROP SEQUENCE` / `ALTER SEQUENCE` token slice.
/// Returns `None` when the statement is not a sequence DDL statement.
fn parse_sequence_ddl_statement_tokens(
    tokens: &[TokenWithSpan],
) -> Result<Option<(usize, SequenceDdlExtra)>, Error> {
    let first = next_non_trivia_token(tokens, 0);
    if first >= tokens.len() {
        return Ok(None);
    }
    let word_is = |index: usize, expected: &str| {
        tokens
            .get(index)
            .is_some_and(|token| token_is_unquoted_word(&token.token, expected))
    };
    if word_is(first, "SHOW") {
        let create = next_non_trivia_token(tokens, first + 1);
        if !word_is(create, "CREATE") {
            return Ok(None);
        }
        let sequence = next_non_trivia_token(tokens, create + 1);
        if !word_is(sequence, "SEQUENCE") {
            return Ok(None);
        }
        let (schema, name, after) = parse_qualified_name_tokens(tokens, sequence + 1)?;
        return Ok(Some((after, SequenceDdlExtra::ShowCreate { schema, name })));
    }
    if word_is(first, "CREATE") {
        let sequence = next_non_trivia_token(tokens, first + 1);
        if !word_is(sequence, "SEQUENCE") {
            return Ok(None);
        }
        let mut pos = next_non_trivia_token(tokens, sequence + 1);
        let mut if_not_exists = false;
        if word_is(pos, "IF") {
            let not = next_non_trivia_token(tokens, pos + 1);
            if word_is(not, "NOT") {
                let exists = next_non_trivia_token(tokens, not + 1);
                if word_is(exists, "EXISTS") {
                    pos = next_non_trivia_token(tokens, exists + 1);
                    if_not_exists = true;
                }
            }
        }
        let (schema, name, after_name) = parse_qualified_name_tokens(tokens, pos)?;
        let (options, end) = parse_sequence_option_tail_tokens(tokens, after_name, true)?;
        return Ok(Some((
            end,
            SequenceDdlExtra::Create {
                if_not_exists,
                schema,
                name,
                options,
            },
        )));
    }
    if word_is(first, "DROP") {
        let sequence = next_non_trivia_token(tokens, first + 1);
        if !word_is(sequence, "SEQUENCE") {
            return Ok(None);
        }
        let mut pos = next_non_trivia_token(tokens, sequence + 1);
        let mut if_exists = false;
        if word_is(pos, "IF") {
            let exists = next_non_trivia_token(tokens, pos + 1);
            if word_is(exists, "EXISTS") {
                pos = next_non_trivia_token(tokens, exists + 1);
                if_exists = true;
            }
        }
        let mut sequences = Vec::new();
        loop {
            let (schema, name, next) = parse_qualified_name_tokens(tokens, pos)?;
            sequences.push((schema, name));
            let after = next_non_trivia_token(tokens, next);
            if matches!(
                tokens.get(after).map(|token| &token.token),
                Some(Token::Comma)
            ) {
                pos = next_non_trivia_token(tokens, after + 1);
                continue;
            }
            pos = next;
            break;
        }
        return Ok(Some((
            pos,
            SequenceDdlExtra::Drop {
                if_exists,
                sequences,
            },
        )));
    }
    if word_is(first, "ALTER") {
        let sequence = next_non_trivia_token(tokens, first + 1);
        if !word_is(sequence, "SEQUENCE") {
            return Ok(None);
        }
        let mut pos = next_non_trivia_token(tokens, sequence + 1);
        let mut if_exists = false;
        if word_is(pos, "IF") {
            let exists = next_non_trivia_token(tokens, pos + 1);
            if word_is(exists, "EXISTS") {
                pos = next_non_trivia_token(tokens, exists + 1);
                if_exists = true;
            }
        }
        let (schema, name, after_name) = parse_qualified_name_tokens(tokens, pos)?;
        let (options, end) = parse_sequence_option_tail_tokens(tokens, after_name, false)?;
        return Ok(Some((
            end,
            SequenceDdlExtra::Alter {
                if_exists,
                schema,
                name,
                options,
            },
        )));
    }
    Ok(None)
}

/// Normalize statement-initial sequence DDL statements into plain `SHOW TABLES`
/// stubs on the token stream and return `(statement ordinal, extra)` for each
/// rewritten statement (plus the first error, if any).
fn normalize_sequence_ddl_tokens(
    tokens: Vec<TokenWithSpan>,
) -> (Vec<TokenWithSpan>, SequenceDdlExtras, Option<Error>) {
    let mut out = Vec::with_capacity(tokens.len());
    let mut extras = Vec::new();
    let mut error = None;
    let mut i = 0usize;
    let mut at_statement_start = true;
    let mut stmt_index = 0usize;
    while i < tokens.len() {
        let token = &tokens[i];
        if matches!(token.token, Token::Whitespace(_)) {
            out.push(token.clone());
            i += 1;
            continue;
        }
        if matches!(token.token, Token::SemiColon) {
            out.push(token.clone());
            at_statement_start = true;
            i += 1;
            continue;
        }
        if at_statement_start {
            at_statement_start = false;
            let current_index = stmt_index;
            stmt_index += 1;
            let end = tokens[i..]
                .iter()
                .position(|t| matches!(t.token, Token::SemiColon))
                .map_or(tokens.len(), |rel| i + rel);
            match parse_sequence_ddl_statement_tokens(&tokens[i..end]) {
                Ok(Some((consumed, extra))) => {
                    if consumed == 0 {
                        out.push(token.clone());
                        i += 1;
                        continue;
                    }
                    let span = tokens[i].span;
                    out.extend(show_tables_placeholder_tokens(span));
                    extras.push((current_index, extra));
                    i += consumed;
                    continue;
                }
                Ok(None) => {}
                Err(err) => {
                    error = Some(err);
                    break;
                }
            }
        }
        out.push(token.clone());
        i += 1;
    }
    if error.is_some() {
        out.extend_from_slice(&tokens[i..]);
    }
    (out, extras, error)
}

/// Parse SQL with the TiDB dialect after normalizing type aliases and
/// token-level syntax extensions on the token stream.
/// Output of the tokenized parse pass: the sqlparser statements plus the
/// side-channel flags collected by token normalization.
#[derive(Default)]
pub(crate) struct ParsedStatements {
    pub statements: Vec<Statement>,
    /// `(statement ordinal, override)` overrides for `SHOW` forms
    /// canonicalized to `SHOW TABLES` because sqlparser has no native variant
    /// for them.
    pub show_overrides: Vec<(usize, ShowOverride)>,
    pub group_by_order_seen: bool,
    pub cte_materialize_hints: Vec<(String, CteMaterialize)>,
    pub into_outfile: bool,
    pub explain_formats: Vec<Option<ExplainFormat>>,
    pub drop_global_temporary: Vec<bool>,
    pub as_of_count: usize,
    pub begin_as_of: Vec<Option<String>>,
    pub view_check_options: Vec<Option<String>>,
    pub create_affinities: Vec<Option<String>>,
    pub create_checks: Vec<Vec<CheckDef>>,
    pub create_placement: Vec<Option<String>>,
    pub shard_row_id_bits: Option<u32>,
    pub pre_split_regions: Option<u32>,
    pub auto_id_cache: Option<String>,
    pub auto_random_base: Option<i64>,
    pub partial_index_predicates: Vec<(String, String)>,
    pub tidb_table_error: Option<Error>,
    pub analyze_extras: AnalyzeTableExtras,
    pub analyze_incremental: bool,
    pub sequence_ddl_extras: SequenceDdlExtras,
    pub sequence_ddl_error: Option<Error>,
    pub load_extras: LoadDataExtras,
    pub load_data_error: Option<Error>,
    /// `(statement ordinal, operation ordinal, override)` for `ALTER TABLE`
    /// operations canonicalized to `ALGORITHM = DEFAULT` placeholders.
    pub alter_spec_overrides: AlterSpecOverrides,
    /// `(statement ordinal, operation ordinal)` for `ALTER TABLE … ADD COLUMN
    /// IF NOT EXISTS` operations whose clause sqlparser drops.
    pub add_column_if_not_exists: Vec<(usize, usize)>,
    /// `(statement ordinal, clause ordinal, targets)` for `SELECT ... FOR
    /// UPDATE|SHARE OF <targets>` clauses with multiple targets.
    pub lock_of_overrides: LockOfOverrides,
    /// Statement ordinals of `CREATE INDEX … TYPE HYPO` statements.
    pub create_index_hypo: Vec<usize>,
    /// Structured index options (global, invisible, primary key clustering)
    /// keyed by `(statement ordinal, index definition ordinal)`.
    pub index_options_overrides: IndexOptionsOverrides,
    /// Structured flags for inline column-level `PRIMARY KEY` definitions,
    /// keyed by statement ordinal.
    pub inline_primary_key_overrides: InlinePrimaryKeyOverrides,
    /// Structured binary-literal flags for `ENUM`/`SET` column types keyed by
    /// statement ordinal.
    pub enum_set_binary_overrides: EnumSetBinaryOverrides,
    /// Prepared statement source slots: the `FROM` value for
    /// `PREPARE name FROM <value>`, or `None` for the `AS <statement>` form.
    pub prepares: Vec<Option<String>>,
    /// TiDB `TTL` table options recorded per CREATE TABLE statement.
    pub ttls: Vec<Option<TtlInfo>>,
    /// Invalid `TTL_ENABLE`/`TTL_JOB_INTERVAL`/temporary-table TTL config.
    pub ttl_error: Option<Error>,
    /// Statement-initial misc allowlist statements keyed by statement ordinal.
    pub misc_ops: Vec<(usize, SealdbStatement)>,
    /// First error raised by the misc allowlist normalization.
    pub misc_error: Option<Error>,
}

pub(crate) fn parse_sql_statements(sql: &str) -> Result<ParsedStatements, ParserError> {
    let dialect = TiDBDialect::new();
    let tokens = Tokenizer::new(&dialect, sql)
        .with_unescape(true)
        .tokenize_with_location()?;
    let (tokens, misc_ops, misc_error) = normalize_misc_allowlist_tokens(sql, tokens);
    if let Some(err) = misc_error {
        return Ok(ParsedStatements {
            misc_error: Some(err),
            ..Default::default()
        });
    }
    let (tokens, prepares) = normalize_prepare_from_tokens(sql, tokens);
    let (tokens, ttls, ttl_error) = normalize_create_table_ttl_tokens(sql, tokens);
    if let Some(err) = ttl_error {
        return Ok(ParsedStatements {
            ttl_error: Some(err),
            ..Default::default()
        });
    }
    let tokens = expand_tidb_comment_hints_tokens(&dialect, tokens)?;
    let tokens = normalize_numeric_prefixed_identifiers_tokens(&dialect, tokens);
    let (tokens, sequence_ddl_extras, sequence_ddl_error) = normalize_sequence_ddl_tokens(tokens);
    if let Some(err) = sequence_ddl_error {
        return Ok(ParsedStatements {
            sequence_ddl_error: Some(err),
            ..Default::default()
        });
    }
    let (tokens, load_extras, load_data_error) = normalize_load_data_tokens(tokens);
    if let Some(err) = load_data_error {
        return Ok(ParsedStatements {
            load_data_error: Some(err),
            ..Default::default()
        });
    }
    let (tokens, analyze_extras, analyze_incremental) = normalize_analyze_table_tokens(tokens);
    let (tokens, create_placement) = normalize_create_table_placement_tokens(tokens);
    let (tokens, create_checks) = normalize_create_table_checks_tokens(sql, tokens);
    let (tokens, create_affinities, mut alter_spec_overrides) =
        normalize_affinity_options_tokens(tokens);
    let (tokens, mut tidb_table_options) = normalize_tidb_table_options_tokens(sql, tokens);
    if let Some(err) = tidb_table_options.error {
        return Ok(ParsedStatements {
            tidb_table_error: Some(err),
            ..Default::default()
        });
    }
    let tokens = normalize_type_alias_tokens(tokens);
    let tokens = strip_delete_star_targets_tokens(tokens);
    let tokens = normalize_lock_in_share_mode_tokens(tokens);
    let (tokens, group_by_order_seen) = normalize_group_by_order_tokens(tokens);
    let tokens = normalize_tablesample_tokens(tokens);
    let tokens = normalize_backslash_null_tokens(tokens);
    let tokens = normalize_alter_drop_key_tokens(tokens);
    let (tokens, mut show_overrides) = normalize_show_catalog_tokens(tokens);
    let (tokens, extended_overrides) = normalize_show_extended_tokens(tokens);
    show_overrides.extend(extended_overrides);
    let (tokens, describe_overrides) = normalize_describe_column_tokens(tokens);
    show_overrides.extend(describe_overrides);
    let (tokens, add_column_if_not_exists) = normalize_alter_add_columns_tokens(tokens);
    let (tokens, lock_of_overrides) = normalize_lock_of_list_tokens(tokens);
    let (tokens, comment_overrides) = normalize_alter_table_comment_tokens(tokens);
    alter_spec_overrides.extend(comment_overrides);
    let (tokens, option_overrides) = normalize_alter_table_mixed_options_tokens(tokens);
    alter_spec_overrides.extend(option_overrides);
    let (tokens, spec_overrides) = normalize_alter_spec_tokens(tokens);
    alter_spec_overrides.extend(spec_overrides);
    let (tokens, invisible_index_overrides) = normalize_index_visibility_tokens(tokens);
    let tokens = normalize_table_statement_tokens(tokens);
    let (tokens, into_outfile) = normalize_into_outfile_tokens(tokens);
    let (tokens, cte_materialize_hints) = normalize_cte_materialized_tokens(tokens);
    let (tokens, explain_formats) = normalize_explain_format_tokens(tokens);
    let (tokens, drop_global_temporary) = normalize_drop_global_temporary_tokens(tokens);
    let (tokens, cluster_index_overrides, cluster_inline_overrides) =
        normalize_primary_key_clustered_tokens(tokens);
    let (tokens, grants_overrides) = normalize_show_grants_tokens(tokens);
    show_overrides.extend(grants_overrides);
    show_overrides.sort_by_key(|(index, _)| *index);
    let tokens = normalize_weight_string_padding_tokens(tokens);
    let (tokens, hypo_overrides, create_index_hypo) = normalize_hypo_ddl_tokens(tokens);
    alter_spec_overrides.extend(hypo_overrides);
    let tokens = normalize_comment_double_quotes_tokens(tokens);
    let (tokens, enum_set_binary_overrides) = normalize_enum_set_tokens(tokens);
    let tokens = normalize_insert_partition_columns_tokens(tokens);
    let tokens = normalize_create_database_placement_tokens(tokens);
    let tokens = normalize_qualified_column_names_tokens(tokens);
    let tokens = normalize_foreign_key_expression_columns_tokens(tokens);
    let (tokens, as_of_count, begin_as_of) = normalize_as_of_timestamp_tokens(sql, tokens);
    let tokens = normalize_definer_accounts_tokens(tokens);
    let tokens = normalize_mysql_union_derived_parens_tokens(tokens);
    let tokens = normalize_mysql_paren_from_tokens(tokens);
    let (tokens, view_check_options) = normalize_view_check_option_tokens(tokens);
    let statements = Parser::new(&dialect)
        .with_tokens_with_locations(tokens)
        .parse_statements()?;
    let mut index_options_overrides = invisible_index_overrides;
    index_options_overrides.extend(std::mem::take(
        &mut tidb_table_options.index_option_overrides,
    ));
    index_options_overrides.extend(cluster_index_overrides);
    let index_options_overrides = merge_index_option_overrides(index_options_overrides);
    let mut inline_primary_key_overrides =
        std::mem::take(&mut tidb_table_options.inline_primary_key_overrides);
    inline_primary_key_overrides.extend(cluster_inline_overrides);
    let inline_primary_key_overrides =
        merge_inline_primary_key_overrides(inline_primary_key_overrides);
    Ok(ParsedStatements {
        statements,
        show_overrides,
        group_by_order_seen,
        cte_materialize_hints,
        into_outfile,
        explain_formats,
        drop_global_temporary,
        as_of_count,
        begin_as_of,
        view_check_options,
        create_affinities,
        create_checks,
        create_placement,
        shard_row_id_bits: tidb_table_options.shard_row_id_bits,
        pre_split_regions: tidb_table_options.pre_split_regions,
        auto_id_cache: tidb_table_options.auto_id_cache,
        auto_random_base: tidb_table_options.auto_random_base,
        partial_index_predicates: tidb_table_options.partial_index_predicates,
        tidb_table_error: None,
        analyze_extras,
        analyze_incremental,
        sequence_ddl_extras,
        sequence_ddl_error: None,
        load_extras,
        load_data_error: None,
        alter_spec_overrides,
        add_column_if_not_exists,
        lock_of_overrides,
        create_index_hypo,
        index_options_overrides,
        inline_primary_key_overrides,
        enum_set_binary_overrides,
        prepares,
        ttls,
        ttl_error: None,
        misc_ops,
        misc_error: None,
    })
}

/// Marker optimizer hint carrying MySQL `UPDATE IGNORE` / `DELETE IGNORE` to
/// lowering.
pub(crate) const DML_IGNORE_HINT: &str = "SEALDB_DML_IGNORE";

fn dml_ignore_hint() -> OptimizerHint {
    OptimizerHint {
        prefix: String::new(),
        text: DML_IGNORE_HINT.to_string(),
        style: OptimizerHintStyle::MultiLine,
    }
}

/// MySQL `UPDATE IGNORE …` / `DELETE IGNORE …`: sqlparser's DML grammar has
/// no `IGNORE` modifier, so consume it and carry the flag on the statement's
/// optimizer hints.
fn parse_tidb_dml_ignore(parser: &mut Parser) -> Option<Result<Statement, ParserError>> {
    let is_update = peek_unquoted_word_is(parser, "UPDATE");
    let is_delete = !is_update && peek_unquoted_word_is(parser, "DELETE");
    if !(is_update || is_delete) || !peek_nth_unquoted_word_is(parser, 1, "IGNORE") {
        return None;
    }
    let token = parser.next_token();
    parser.next_token(); // IGNORE
    if is_update {
        match parser.parse_update(token) {
            Ok(Statement::Update(mut update)) => {
                update.optimizer_hints.insert(0, dml_ignore_hint());
                Some(Ok(Statement::Update(update)))
            }
            Ok(other) => Some(Ok(other)),
            Err(err) => Some(Err(err)),
        }
    } else {
        match parser.parse_delete(token) {
            Ok(Statement::Delete(mut delete)) => {
                delete.optimizer_hints.insert(0, dml_ignore_hint());
                Some(Ok(Statement::Delete(delete)))
            }
            Ok(other) => Some(Ok(other)),
            Err(err) => Some(Err(err)),
        }
    }
}

/// MySQL/TiDB accept the plural object keyword `DROP TABLES …`. Parse it as
/// the equivalent `DROP TABLE` statement.
fn parse_tidb_drop_tables(parser: &mut Parser) -> Option<Result<Statement, ParserError>> {
    if !(peek_unquoted_word_is(parser, "DROP") && peek_nth_unquoted_word_is(parser, 1, "TABLES")) {
        return None;
    }
    parser.next_token(); // DROP
    parser.next_token(); // TABLES
    let if_exists = parser.parse_keywords(&[Keyword::IF, Keyword::EXISTS]);
    let names = match parser.parse_comma_separated(|p| p.parse_object_name(false)) {
        Ok(names) => names,
        Err(err) => return Some(Err(err)),
    };
    let loc = parser.peek_token_ref().span.start;
    let cascade = parser.parse_keyword(Keyword::CASCADE);
    let restrict = parser.parse_keyword(Keyword::RESTRICT);
    let purge = parser.parse_keyword(Keyword::PURGE);
    if cascade && restrict {
        return Some(Err(ParserError::ParserError(format!(
            "Cannot specify both CASCADE and RESTRICT in DROP at {loc}"
        ))));
    }
    let table = if parser.parse_keyword(Keyword::ON) {
        match parser.parse_object_name(false) {
            Ok(name) => Some(name),
            Err(err) => return Some(Err(err)),
        }
    } else {
        None
    };
    Some(Ok(Statement::Drop {
        object_type: ObjectType::Table,
        if_exists,
        names,
        cascade,
        restrict,
        purge,
        temporary: false,
        table,
    }))
}

/// TiDB `NEXT VALUE FOR <sequence>` is a synonym for `nextval(<sequence>)`.
/// sqlparser has no grammar for it, so parse it as the function call directly;
/// the argument stays a sequence name (the planner never resolves it as a
/// column).
fn parse_next_value_for(parser: &mut Parser) -> Option<Result<Expr, ParserError>> {
    if !(peek_unquoted_word_is(parser, "NEXT")
        && peek_nth_unquoted_word_is(parser, 1, "VALUE")
        && peek_nth_unquoted_word_is(parser, 2, "FOR"))
    {
        return None;
    }
    parser.next_token(); // NEXT
    parser.next_token(); // VALUE
    parser.next_token(); // FOR
    let name = match parser.parse_object_name(false) {
        Ok(name) => name,
        Err(err) => return Some(Err(err)),
    };
    let parts: Vec<Ident> = name
        .0
        .iter()
        .filter_map(|part| part.as_ident().cloned())
        .collect();
    if parts.len() != name.0.len() || parts.is_empty() {
        return Some(Err(ParserError::ParserError(
            "expected sequence name in NEXT VALUE FOR".to_string(),
        )));
    }
    let arg = if parts.len() == 1 {
        Expr::Identifier(parts.into_iter().next().expect("single part"))
    } else {
        Expr::CompoundIdentifier(parts)
    };
    Some(Ok(Expr::Function(Function {
        name: ObjectName::from(vec![Ident::new("nextval")]),
        uses_odbc_syntax: false,
        parameters: FunctionArguments::None,
        args: FunctionArguments::List(FunctionArgumentList {
            duplicate_treatment: None,
            args: vec![FunctionArg::Unnamed(FunctionArgExpr::Expr(arg))],
            clauses: Vec::new(),
        }),
        within_group: Vec::new(),
        filter: None,
        null_treatment: None,
        over: None,
    })))
}

/// Convert a MySQL binary literal word (`0b101`) to the hex digits of its
/// byte-aligned value (`"05"`), matching the raw bytes of `X'05'`.
fn mysql_bit_literal_hex(word: &str) -> Option<String> {
    let bits = word
        .strip_prefix("0b")
        .or_else(|| word.strip_prefix("0B"))?;
    if bits.is_empty() || bits.len() > 128 || !bits.bytes().all(|b| matches!(b, b'0' | b'1')) {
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

/// Index (relative to the current token, which must be the `(`) of the token
/// that closes the parenthesised group, or `None` at end of input.
fn matching_paren_index(parser: &Parser, open_index: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut index = open_index;
    loop {
        match &parser.peek_nth_token_ref(index).token {
            Token::LParen => depth += 1,
            Token::RParen => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(index);
                }
            }
            Token::EOF => return None,
            _ => {}
        }
        index += 1;
    }
}

/// Whether the parenthesised group starting at `open_index` has an unquoted
/// `expected` word at its top nesting level.
fn paren_has_top_level_word(parser: &Parser, open_index: usize, expected: &str) -> bool {
    let mut depth = 0usize;
    let mut index = open_index;
    loop {
        match &parser.peek_nth_token_ref(index).token {
            Token::LParen => depth += 1,
            Token::RParen => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return false;
                }
            }
            Token::Word(word)
                if depth == 1
                    && word.quote_style.is_none()
                    && word.value.eq_ignore_ascii_case(expected) =>
            {
                return true;
            }
            Token::EOF => return false,
            _ => {}
        }
        index += 1;
    }
}

/// MySQL composite interval units (longest first so prefixes cannot win).
const COMPOSITE_INTERVAL_UNITS: [&str; 11] = [
    "SECOND_MICROSECOND",
    "MINUTE_MICROSECOND",
    "HOUR_MICROSECOND",
    "DAY_MICROSECOND",
    "MINUTE_SECOND",
    "HOUR_SECOND",
    "HOUR_MINUTE",
    "DAY_SECOND",
    "DAY_MINUTE",
    "YEAR_MONTH",
    "DAY_HOUR",
];

fn is_composite_interval_unit(word: &str) -> bool {
    COMPOSITE_INTERVAL_UNITS
        .iter()
        .any(|unit| unit.eq_ignore_ascii_case(word))
}

/// Scans past the value expression of `INTERVAL <value>` (tokens after the
/// `INTERVAL` keyword) and returns the composite unit that terminates it, if
/// any. Stops at a single-field unit or an expression boundary.
fn composite_interval_unit_ahead(parser: &Parser) -> Option<String> {
    let mut depth = 0i32;
    let mut index = 1usize;
    loop {
        match &parser.peek_nth_token_ref(index).token {
            Token::LParen => depth += 1,
            Token::RParen => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
            }
            Token::Comma if depth == 0 => return None,
            Token::SemiColon | Token::EOF => return None,
            Token::Word(word) if depth == 0 && word.quote_style.is_none() => {
                if is_composite_interval_unit(&word.value) {
                    return Some(word.value.to_ascii_uppercase());
                }
                if is_interval_unit_word(&word.value) {
                    return None;
                }
            }
            _ => {}
        }
        index += 1;
    }
}

/// Parse `INTERVAL <expr> <composite unit>`.
fn parse_composite_interval(parser: &mut Parser, unit: String) -> Result<Expr, ParserError> {
    parser.next_token(); // INTERVAL
    let value = parser.parse_expr()?;
    parser.next_token(); // composite unit
    Ok(Expr::Interval(Interval {
        value: Box::new(value),
        leading_field: Some(DateTimeField::Custom(Ident::new(unit))),
        leading_precision: None,
        last_field: None,
        fractional_seconds_precision: None,
    }))
}

/// Whether the current statement starts with `SET` and has a top-level `:=`
/// assignment operator before the statement terminator.
fn tidb_set_has_assign_operator(parser: &Parser) -> bool {
    if !peek_unquoted_word_is(parser, "SET") {
        return false;
    }
    let mut depth = 0usize;
    let mut index = 0usize;
    loop {
        match &parser.peek_nth_token_ref(index).token {
            Token::LParen => depth += 1,
            Token::RParen => depth = depth.saturating_sub(1),
            Token::Assignment if depth == 0 => return true,
            Token::SemiColon | Token::EOF => return false,
            _ => {}
        }
        index += 1;
    }
}

fn parse_tidb_set_assignment(parser: &mut Parser) -> Result<SetAssignment, ParserError> {
    let scope =
        match parser.parse_one_of_keywords(&[Keyword::GLOBAL, Keyword::SESSION, Keyword::LOCAL]) {
            Some(Keyword::GLOBAL) => Some(ContextModifier::Global),
            Some(Keyword::SESSION) => Some(ContextModifier::Session),
            Some(Keyword::LOCAL) => Some(ContextModifier::Local),
            _ => None,
        };
    let name = parser.parse_object_name(false)?;
    if !(parser.consume_token(&Token::Eq)
        || parser.consume_token(&Token::Assignment)
        || parser.parse_keyword(Keyword::TO))
    {
        return parser.expected_ref("assignment operator", parser.peek_token_ref());
    }
    let value = parser.parse_expr()?;
    Ok(SetAssignment { scope, name, value })
}

/// Parse MySQL `SET` statements that use the `:=` assignment operator.
fn parse_tidb_set(parser: &mut Parser) -> Option<Result<Statement, ParserError>> {
    if !tidb_set_has_assign_operator(parser) {
        return None;
    }
    parser.next_token(); // SET
    let mut assignments = Vec::new();
    loop {
        match parse_tidb_set_assignment(parser) {
            Ok(assignment) => assignments.push(assignment),
            Err(err) => return Some(Err(err)),
        }
        if matches!(parser.peek_token_ref().token, Token::Comma) {
            parser.next_token();
            continue;
        }
        break;
    }
    let statement = if assignments.len() == 1 {
        let SetAssignment { scope, name, value } = assignments.remove(0);
        Set::SingleAssignment {
            scope,
            hivevar: false,
            variable: name,
            values: vec![value],
        }
    } else {
        Set::MultipleAssignments { assignments }
    };
    Some(Ok(statement.into()))
}

/// Parse `EXTRACT(<composite unit> FROM <expr>)`.
fn parse_composite_extract(parser: &mut Parser) -> Result<Expr, ParserError> {
    parser.next_token(); // EXTRACT
    parser.expect_token(&Token::LParen)?;
    let unit = match parser.next_token().token {
        Token::Word(word) => word.value.to_ascii_uppercase(),
        token => {
            return Err(ParserError::ParserError(format!(
                "expected composite interval unit, found {token}"
            )));
        }
    };
    parser.expect_keyword(Keyword::FROM)?;
    let expr = parser.parse_expr()?;
    parser.expect_token(&Token::RParen)?;
    Ok(Expr::Extract {
        field: DateTimeField::Custom(Ident::new(unit)),
        expr: Box::new(expr),
        syntax: ExtractSyntax::From,
    })
}

/// keywords that may follow a parenthesised `INTERVAL (expr)` value, making
/// it an interval literal rather than the `INTERVAL(N, …)` function call.
fn is_interval_unit_word(word: &str) -> bool {
    matches!(
        word.to_ascii_uppercase().as_str(),
        "YEAR"
            | "YEARS"
            | "QUARTER"
            | "QUARTERS"
            | "MONTH"
            | "MONTHS"
            | "WEEK"
            | "WEEKS"
            | "DAY"
            | "DAYS"
            | "HOUR"
            | "HOURS"
            | "MINUTE"
            | "MINUTES"
            | "SECOND"
            | "SECONDS"
            | "MICROSECOND"
            | "MICROSECONDS"
            | "YEAR_MONTH"
            | "DAY_HOUR"
            | "DAY_MINUTE"
            | "DAY_SECOND"
            | "HOUR_MINUTE"
            | "HOUR_SECOND"
            | "MINUTE_SECOND"
            | "DAY_MICROSECOND"
            | "HOUR_MICROSECOND"
            | "MINUTE_MICROSECOND"
            | "SECOND_MICROSECOND"
    )
}

/// Name of the `DataType::Custom` that carries a `CAST(… AS CHAR CHARSET cs)`
/// target charset. Lowering maps it back to `char charset <cs> [array]`.
pub fn cast_charset_type() -> ObjectName {
    ObjectName::from(vec![Ident::new("CHAR"), Ident::new("CHARSET")])
}

/// Parse `CAST(expr AS CHAR[(n)] [CHARSET|CHARACTER SET] cs [ARRAY])`.
///
/// `maybe_parse` reverts if the CAST has no charset clause, so ordinary casts
/// fall through to sqlparser's own `CAST` grammar.
fn parse_cast_charset(parser: &mut Parser) -> Result<Expr, ParserError> {
    parser.next_token(); // CAST
    parser.expect_token(&Token::LParen)?;
    let expr = parser.parse_expr()?;
    parser.expect_keyword(Keyword::AS)?;
    let data_type = parser.parse_data_type()?;
    if !matches!(data_type, DataType::Char(_)) {
        return Err(ParserError::ParserError(
            "expected CHAR type before CHARSET".to_string(),
        ));
    }
    if !(parser.parse_keyword(Keyword::CHARSET)
        || parser.parse_keywords(&[Keyword::CHARACTER, Keyword::SET]))
    {
        return Err(ParserError::ParserError(
            "expected CHARSET or CHARACTER SET".to_string(),
        ));
    }
    let charset = match parser.next_token().token {
        Token::Word(word) => word.value,
        token => {
            return Err(ParserError::ParserError(format!(
                "expected charset name, found {token}"
            )));
        }
    };
    let array = parser.parse_keyword(Keyword::ARRAY);
    parser.expect_token(&Token::RParen)?;
    let mut modifiers = vec![charset];
    if array {
        modifiers.push("ARRAY".to_string());
    }
    Ok(Expr::Cast {
        kind: CastKind::Cast,
        expr: Box::new(expr),
        data_type: DataType::Custom(cast_charset_type(), modifiers),
        format: None,
    })
}

/// Whether `TRIM(` omits its trim pattern (`TRIM([BOTH|LEADING|TRAILING] FROM
/// <expr>)`), which sqlparser's TRIM grammar cannot parse because it expects
/// an expression before `FROM`.
fn trim_missing_pattern_ahead(parser: &Parser) -> bool {
    let mut index = 2usize; // TRIM is index 0, `(` is index 1
    if matches!(
        &parser.peek_nth_token_ref(index).token,
        Token::Word(word)
            if matches!(
                word.keyword,
                Keyword::BOTH | Keyword::LEADING | Keyword::TRAILING
            )
    ) {
        index += 1;
    }
    matches!(
        &parser.peek_nth_token_ref(index).token,
        Token::Word(word) if word.quote_style.is_none() && word.keyword == Keyword::FROM
    )
}

/// Parse `TRIM([BOTH|LEADING|TRAILING] FROM <expr>)` with the MySQL default
/// single-space trim pattern filled in as an explicit `trim_what`.
fn parse_trim_missing_pattern(parser: &mut Parser) -> Result<Expr, ParserError> {
    parser.next_token(); // TRIM
    parser.expect_token(&Token::LParen)?;
    let trim_where = match &parser.peek_token_ref().token {
        Token::Word(word)
            if word.quote_style.is_none()
                && matches!(
                    word.keyword,
                    Keyword::BOTH | Keyword::LEADING | Keyword::TRAILING
                ) =>
        {
            Some(parser.parse_trim_where()?)
        }
        _ => None,
    };
    parser.expect_keyword(Keyword::FROM)?;
    let expr = parser.parse_expr()?;
    parser.expect_token(&Token::RParen)?;
    Ok(Expr::Trim {
        expr: Box::new(expr),
        trim_where,
        trim_what: Some(Box::new(Expr::Value(
            Value::SingleQuotedString(" ".to_string()).into(),
        ))),
        trim_characters: None,
    })
}

fn parse_char_using(parser: &mut Parser) -> Result<Expr, ParserError> {
    parser.next_token(); // CHAR
    parser.expect_token(&Token::LParen)?;
    let mut args: Vec<FunctionArg> = Vec::new();
    loop {
        let expr = parser.parse_expr()?;
        args.push(FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)));
        if matches!(parser.peek_token_ref().token, Token::Comma) {
            parser.next_token();
            continue;
        }
        break;
    }
    match &parser.peek_token_ref().token {
        Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case("USING") =>
        {
            parser.next_token();
        }
        token => {
            return Err(ParserError::ParserError(format!(
                "expected USING in CHAR(...), found {token}"
            )));
        }
    }
    let charset = match parser.next_token().token {
        Token::Word(word) if word.quote_style.is_none() => word.value.to_ascii_lowercase(),
        token => {
            return Err(ParserError::ParserError(format!(
                "expected charset name after USING, found {token}"
            )));
        }
    };
    parser.expect_token(&Token::RParen)?;
    args.push(FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Value(
        Value::SingleQuotedString(charset).into(),
    ))));
    Ok(Expr::Function(Function {
        name: ObjectName::from(vec![Ident::new(internal::CHAR_USING)]),
        uses_odbc_syntax: false,
        parameters: FunctionArguments::None,
        args: FunctionArguments::List(FunctionArgumentList {
            duplicate_treatment: None,
            args,
            clauses: Vec::new(),
        }),
        within_group: Vec::new(),
        filter: None,
        null_treatment: None,
        over: None,
    }))
}

impl Dialect for TiDBDialect {
    /// Keep `dialect_of!(parser is MySqlDialect …)` checks inside sqlparser
    /// taking the MySQL path.
    fn dialect(&self) -> TypeId {
        TypeId::of::<MySqlDialect>()
    }

    fn supports_table_versioning(&self) -> bool {
        true
    }

    fn is_identifier_start(&self, ch: char) -> bool {
        self.mysql.is_identifier_start(ch)
    }

    fn is_identifier_part(&self, ch: char) -> bool {
        self.mysql.is_identifier_part(ch)
    }

    fn is_delimited_identifier_start(&self, ch: char) -> bool {
        self.mysql.is_delimited_identifier_start(ch)
    }

    fn identifier_quote_style(&self, identifier: &str) -> Option<char> {
        self.mysql.identifier_quote_style(identifier)
    }

    fn supports_string_literal_backslash_escape(&self) -> bool {
        self.mysql.supports_string_literal_backslash_escape()
    }

    fn supports_string_literal_concatenation(&self) -> bool {
        self.mysql.supports_string_literal_concatenation()
    }

    fn ignores_wildcard_escapes(&self) -> bool {
        self.mysql.ignores_wildcard_escapes()
    }

    fn supports_numeric_prefix(&self) -> bool {
        self.mysql.supports_numeric_prefix()
    }

    fn supports_bitwise_shift_operators(&self) -> bool {
        self.mysql.supports_bitwise_shift_operators()
    }

    fn supports_multiline_comment_hints(&self) -> bool {
        self.mysql.supports_multiline_comment_hints()
    }

    fn get_next_precedence(&self, parser: &Parser) -> Option<Result<u8, ParserError>> {
        // MySQL `expr MOD expr`: sqlparser only knows the `MOD(a, b)` function
        // form and the `%` operator, so recognize the infix keyword here at the
        // same precedence as `*`, `/` and `%`.
        if peek_unquoted_word_is(parser, "MOD") {
            return Some(Ok(self.prec_value(Precedence::MulDivModOp)));
        }
        self.mysql.get_next_precedence(parser)
    }

    fn parse_infix(
        &self,
        parser: &mut Parser,
        expr: &Expr,
        precedence: u8,
    ) -> Option<Result<Expr, ParserError>> {
        if peek_unquoted_word_is(parser, "MOD") {
            parser.next_token();
            let right = match parser.parse_subexpr(precedence) {
                Ok(right) => right,
                Err(err) => return Some(Err(err)),
            };
            return Some(Ok(Expr::BinaryOp {
                left: Box::new(expr.clone()),
                op: BinaryOperator::Modulo,
                right: Box::new(right),
            }));
        }
        self.mysql.parse_infix(parser, expr, precedence)
    }

    fn parse_prefix(&self, parser: &mut Parser) -> Option<Result<Expr, ParserError>> {
        // MySQL/TiDB `! expr` (opcode.Not2): sqlparser's built-in bang prefix
        // uses NOT precedence, but TiDB gives `!` unary `neg` precedence
        // (tighter than binary arithmetic, like unary `-`).
        if matches!(parser.peek_token_ref().token, Token::ExclamationMark) {
            parser.next_token();
            let precedence = self.prec_value(Precedence::MulDivModOp);
            return Some(parser.parse_subexpr(precedence).map(|expr| Expr::UnaryOp {
                op: UnaryOperator::BangNot,
                expr: Box::new(expr),
            }));
        }
        // MySQL `CHARSET(expr)`: a string function whose name is a reserved
        // keyword in sqlparser.
        if peek_unquoted_word_is(parser, "CHARSET")
            && matches!(parser.peek_nth_token_ref(1).token, Token::LParen)
        {
            parser.next_token();
            return Some(parser.parse_function(ObjectName::from(vec![Ident::new("charset")])));
        }
        // MySQL `INTERVAL(N, …)` function call; `INTERVAL (expr) DAY` stays an
        // interval literal and falls through to sqlparser.
        if peek_unquoted_word_is(parser, "INTERVAL") {
            if matches!(parser.peek_nth_token_ref(1).token, Token::LParen) {
                let followed_by_unit = matching_paren_index(parser, 1).is_some_and(|close| {
                    matches!(
                        &parser.peek_nth_token_ref(close + 1).token,
                        Token::Word(word)
                            if word.quote_style.is_none() && is_interval_unit_word(&word.value)
                    )
                });
                if !followed_by_unit {
                    parser.next_token();
                    return Some(
                        parser.parse_function(ObjectName::from(vec![Ident::new("interval")])),
                    );
                }
            } else if let Some(unit) = composite_interval_unit_ahead(parser) {
                return Some(parse_composite_interval(parser, unit));
            }
        }
        // MySQL `CAST(x AS CHAR CHARSET cs)`: sqlparser's CAST grammar stops
        // after the data type and has no charset clause.
        if peek_unquoted_word_is(parser, "CAST")
            && matches!(parser.peek_nth_token_ref(1).token, Token::LParen)
            && (paren_has_top_level_word(parser, 1, "CHARSET")
                || paren_has_top_level_word(parser, 1, "CHARACTER"))
        {
            match parser.maybe_parse(parse_cast_charset) {
                Ok(Some(expr)) => return Some(Ok(expr)),
                Ok(None) => {}
                Err(err) => return Some(Err(err)),
            }
        }
        // MySQL `EXTRACT(<composite unit> FROM <expr>)`: sqlparser's
        // `DateTimeField` only knows single-field units.
        if peek_unquoted_word_is(parser, "EXTRACT")
            && matches!(parser.peek_nth_token_ref(1).token, Token::LParen)
            && matches!(
                &parser.peek_nth_token_ref(2).token,
                Token::Word(word)
                    if word.quote_style.is_none() && is_composite_interval_unit(&word.value)
            )
        {
            return Some(parse_composite_extract(parser));
        }
        // MySQL `CHAR(expr, … USING charset)`: sqlparser's function grammar has
        // no `USING` clause.
        if peek_unquoted_word_is(parser, "CHAR")
            && matches!(parser.peek_nth_token_ref(1).token, Token::LParen)
            && paren_has_top_level_word(parser, 1, "USING")
        {
            return Some(parse_char_using(parser));
        }
        // TiDB `NEXT VALUE FOR <sequence>`: sqlparser's expression grammar has
        // no such prefix; it is the `nextval` function call.
        if let Some(expr) = parse_next_value_for(parser) {
            return Some(expr);
        }
        // MySQL `TRIM([BOTH|LEADING|TRAILING] FROM <expr>)`: sqlparser's TRIM
        // grammar requires a trim pattern expression before `FROM`.
        if peek_unquoted_word_is(parser, "TRIM")
            && matches!(parser.peek_nth_token_ref(1).token, Token::LParen)
            && trim_missing_pattern_ahead(parser)
        {
            return Some(parse_trim_missing_pattern(parser));
        }
        // MySQL binary literal `0b101`: sqlparser's tokenizer folds it into a
        // digit-prefixed Word (MySQL identifiers may start with digits).
        let bit_literal = match &parser.peek_token_ref().token {
            Token::Word(word) if word.quote_style.is_none() => mysql_bit_literal_hex(&word.value),
            _ => None,
        };
        if let Some(hex) = bit_literal {
            let span = parser.peek_token_ref().span;
            parser.next_token();
            return Some(Ok(Expr::Value(
                Value::HexStringLiteral(hex).with_span(span),
            )));
        }
        self.mysql.parse_prefix(parser)
    }

    fn parse_statement(&self, parser: &mut Parser) -> Option<Result<Statement, ParserError>> {
        if let Some(statement) = parse_tidb_transaction(parser) {
            return Some(statement);
        }
        if let Some(statement) = parse_tidb_set(parser) {
            return Some(statement);
        }
        if let Some(statement) = parse_tidb_drop_tables(parser) {
            return Some(statement);
        }
        if let Some(statement) = parse_tidb_dml_ignore(parser) {
            return Some(statement);
        }
        self.mysql.parse_statement(parser)
    }

    fn parse_column_option(
        &self,
        parser: &mut Parser,
    ) -> Result<Option<Result<Option<ColumnOption>, ParserError>>, ParserError> {
        if let Some(option) = self.mysql.parse_column_option(parser)? {
            return Ok(Some(option));
        }
        if peek_unquoted_word_is(parser, "ZEROFILL") {
            parser.next_token();
            return Ok(Some(Ok(Some(ColumnOption::DialectSpecific(vec![
                Token::make_keyword("ZEROFILL"),
            ])))));
        }
        if peek_unquoted_word_is(parser, "BINARY") {
            parser.next_token();
            return Ok(Some(Ok(Some(ColumnOption::DialectSpecific(vec![
                Token::make_keyword("BINARY"),
            ])))));
        }
        if peek_unquoted_word_is(parser, "CHARSET")
            && !matches!(
                parser.peek_nth_token_ref(1).token,
                Token::Eq | Token::LParen
            )
        {
            parser.next_token();
            let name = parser.parse_object_name(false)?;
            return Ok(Some(Ok(Some(ColumnOption::CharacterSet(name)))));
        }
        if peek_unquoted_word_is(parser, "AUTO_RANDOM") {
            let mut tokens = vec![Token::make_keyword("AUTO_RANDOM")];
            parser.next_token();
            if matches!(parser.peek_token_ref().token, Token::LParen) {
                let mut depth = 0usize;
                loop {
                    let token = parser.next_token().token;
                    match token {
                        Token::EOF => {
                            return Err(ParserError::ParserError(
                                "unterminated AUTO_RANDOM column option".to_string(),
                            ));
                        }
                        Token::LParen => depth += 1,
                        Token::RParen => {
                            depth = depth.saturating_sub(1);
                            tokens.push(token);
                            if depth == 0 {
                                break;
                            }
                            continue;
                        }
                        _ => {}
                    }
                    tokens.push(token);
                }
            }
            return Ok(Some(Ok(Some(ColumnOption::DialectSpecific(tokens)))));
        }
        Ok(None)
    }

    fn require_interval_qualifier(&self) -> bool {
        self.mysql.require_interval_qualifier()
    }

    fn supports_limit_comma(&self) -> bool {
        self.mysql.supports_limit_comma()
    }

    fn supports_create_table_select(&self) -> bool {
        self.mysql.supports_create_table_select()
    }

    fn supports_insert_set(&self) -> bool {
        self.mysql.supports_insert_set()
    }

    fn supports_user_host_grantee(&self) -> bool {
        self.mysql.supports_user_host_grantee()
    }

    fn is_table_factor_alias(&self, explicit: bool, kw: &Keyword, parser: &mut Parser) -> bool {
        self.mysql.is_table_factor_alias(explicit, kw, parser)
    }

    fn supports_table_hints(&self) -> bool {
        self.mysql.supports_table_hints()
    }

    fn requires_single_line_comment_whitespace(&self) -> bool {
        self.mysql.requires_single_line_comment_whitespace()
    }

    fn supports_match_against(&self) -> bool {
        self.mysql.supports_match_against()
    }

    fn supports_select_modifiers(&self) -> bool {
        self.mysql.supports_select_modifiers()
    }

    fn supports_set_names(&self) -> bool {
        self.mysql.supports_set_names()
    }

    fn supports_comma_separated_set_assignments(&self) -> bool {
        self.mysql.supports_comma_separated_set_assignments()
    }

    fn supports_update_order_by(&self) -> bool {
        self.mysql.supports_update_order_by()
    }

    fn supports_data_type_signed_suffix(&self) -> bool {
        self.mysql.supports_data_type_signed_suffix()
    }

    fn supports_cross_join_constraint(&self) -> bool {
        self.mysql.supports_cross_join_constraint()
    }

    fn supports_double_ampersand_operator(&self) -> bool {
        self.mysql.supports_double_ampersand_operator()
    }

    fn supports_binary_kw_as_cast(&self) -> bool {
        self.mysql.supports_binary_kw_as_cast()
    }

    fn supports_comment_optimizer_hint(&self) -> bool {
        self.mysql.supports_comment_optimizer_hint()
    }

    fn supports_constraint_keyword_without_name(&self) -> bool {
        self.mysql.supports_constraint_keyword_without_name()
    }

    fn supports_key_column_option(&self) -> bool {
        self.mysql.supports_key_column_option()
    }

    fn supports_group_by_with_modifier(&self) -> bool {
        self.mysql.supports_group_by_with_modifier()
    }

    fn supports_left_associative_joins_without_parens(&self) -> bool {
        self.mysql.supports_left_associative_joins_without_parens()
    }
}
