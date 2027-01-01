use std::any::TypeId;

use sqlparser::ast::{BinaryOperator, ColumnOption, Expr, Statement, UnaryOperator};
use sqlparser::dialect::{Dialect, MySqlDialect, Precedence};
use sqlparser::keywords::Keyword;
use sqlparser::parser::{Parser, ParserError};
use sqlparser::tokenizer::Token;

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
///   precedence (same as unary `-`).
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
    matches!(
        &parser.peek_token_ref().token,
        Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(expected)
    )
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
        self.mysql.parse_prefix(parser)
    }

    fn parse_statement(&self, parser: &mut Parser) -> Option<Result<Statement, ParserError>> {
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
