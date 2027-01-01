//! TiKV coprocessor expression capability table.
//!
//! Mirror of TiDB `pkg/expression/infer_pushdown.go` `scalarExprSupportedByTiKV`:
//! a predicate can be pushed into the coprocessor only when every function in
//! it has a TiKV implementation. The list is a closed allowlist (unknown
//! functions stay on the TiDB side), matching TiDB/TiKV's `infer_pushdown`
//! instead of keeping a list of known-unsupported functions.
//!
//! Function sig/charset checks that TiDB performs in the same table (`conv`
//! hybrid/binary-literal cast, `round` with fractional precision, `rand`
//! first-gen seed, and binary-charset `regexp`) are kept alongside it; the
//! binary-charset column lookup needs the planner's schema context and lives
//! in `rule_predicate_push_down::cop_pushable`.

use sealdb_parser::ast::ExprNode;
use sealdb_parser::ast::expressions::FuncCallExpr;
use sealdb_types::Datum;

/// TiDB `scalarExprSupportedByTiKV` allowlist (excluding the four signature-
/// dependent entries handled in [`function_pushable`]).
pub(crate) fn is_tikv_supported_function(name: &str) -> bool {
    matches!(
        name,
        // op functions.
        "and"
            | "or"
            | "xor"
            | "not"
            | "bitand"
            | "bitor"
            | "bitxor"
            | "bitneg"
            | "leftshift"
            | "rightshift"
            | "unaryminus"
            // compare functions.
            | "lt"
            | "le"
            | "eq"
            | "ne"
            | "ge"
            | "gt"
            | "nulleq"
            | "in"
            | "isnull"
            | "like"
            | "istrue"
            | "istrue_with_null"
            | "isfalse"
            // arithmetical functions.
            | "pi"
            | "plus"
            | "minus"
            | "mul"
            | "div"
            | "abs"
            | "mod"
            | "intdiv"
            // math functions.
            | "ceil"
            | "ceiling"
            | "floor"
            | "sqrt"
            | "sign"
            | "ln"
            | "log"
            | "log2"
            | "log10"
            | "exp"
            | "pow"
            | "power"
            | "sin"
            | "asin"
            | "cos"
            | "acos"
            | "atan"
            | "atan2"
            | "cot"
            | "radians"
            | "degrees"
            | "crc32"
            // control flow functions.
            | "case"
            | "if"
            | "ifnull"
            | "coalesce"
            // string functions.
            | "upper"
            | "lower"
            | "length"
            | "bit_length"
            | "concat"
            | "concat_ws"
            | "replace"
            | "ascii"
            | "hex"
            | "reverse"
            | "ltrim"
            | "rtrim"
            | "strcmp"
            | "space"
            | "elt"
            | "field"
            | "from_binary"
            | "to_binary"
            | "mid"
            | "substring"
            | "substr"
            | "char_length"
            | "right"
            // json functions.
            | "json_type"
            | "json_extract"
            | "json_object"
            | "json_array"
            | "json_merge"
            | "json_set"
            | "json_insert"
            | "json_replace"
            | "json_remove"
            | "json_length"
            | "json_merge_patch"
            | "json_unquote"
            | "json_contains"
            | "json_valid"
            | "json_memberof"
            | "json_array_append"
            // vector functions.
            | "vec_dims"
            | "vec_l1_distance"
            | "vec_l2_distance"
            | "vec_negative_inner_product"
            | "vec_cosine_distance"
            | "vec_l2_norm"
            | "vec_as_text"
            // date functions.
            | "date"
            | "week"
            | "datediff"
            | "monthname"
            | "makedate"
            | "time_to_sec"
            | "maketime"
            | "date_format"
            | "date_add"
            | "adddate"
            | "date_sub"
            | "subdate"
            | "hour"
            | "minute"
            | "second"
            | "microsecond"
            | "month"
            | "dayofmonth"
            | "dayofweek"
            | "dayofyear"
            | "weekofyear"
            | "year"
            | "from_days"
            | "period_add"
            | "period_diff"
            | "sysdate"
            // encryption functions.
            | "md5"
            | "sha1"
            | "uncompressed_length"
            // cast (also a dedicated `ExprNode::Cast` in SealDB).
            | "cast"
            // misc functions.
            | "uuid"
    )
}

/// Is `func` (including the signature-specific corners of TiDB's allowlist)
/// implemented by TiKV's coprocessor?
pub(crate) fn function_pushable(func: &FuncCallExpr) -> bool {
    let name = func.name.to_ascii_lowercase();
    match name.as_str() {
        // SealDB parser wrappers that are transparent metadata for TiDB AST
        // nodes: collation, charset introducer, and the `LIKE ... ESCAPE`
        // rewrite (TiDB keeps these as fields on `like`/literal nodes, which
        // TiKV evaluates through the same scalar functions).
        "__collate" | "__utf8mb4_literal" | "__charset_literal" | "__like_escape" => true,
        // TiDB lowers `IS NOT TRUE` / `IS UNKNOWN` to `not(istrue(...))`
        // / `isnull(...)`; SealDB keeps the negated spelling as one node.
        "isnottrue" | "isnotfalse" | "isunknown" | "isnotunknown" => true,
        // TiDB `scalarExprSupportedByTiKV` special cases.
        "conv" => conv_pushable(func),
        "round" => {
            // TiKV has no `RoundWithFrac*` signatures.
            func.args.len() <= 1
        }
        "rand" => {
            // Only `RandWithSeedFirstGen` (a non-constant seed argument) is
            // supported; `rand()` and constant-seed `rand(n)` stay on TiDB.
            func.args.len() == 1 && func.args[0].const_datum().is_none()
        }
        "regexp" | "regexp_like" | "regexp_substr" | "regexp_instr" | "regexp_replace" => true,
        _ => is_tikv_supported_function(&name),
    }
}

/// TiDB rejects pushing `conv(cast(hybrid-or-binary-literal))` because TiKV
/// evaluates the literal differently from TiDB. SealDB represents `b'…'` /
/// `x'…'` literals as `Datum::Bit` and enum/set as `Datum::Enum`; ordinary
/// string literals stay pushable.
fn conv_pushable(func: &FuncCallExpr) -> bool {
    let Some(arg0) = func.args.first() else {
        return false;
    };
    match arg0 {
        ExprNode::Cast(cast) => !matches!(
            cast.expr.as_ref(),
            ExprNode::Value(value)
                if matches!(value.datum, Datum::Bit(_) | Datum::Enum(_))
        ),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sealdb_parser::ast::expressions::{
        BinaryOpExpr, ColumnNameExpr, FuncCallExpr, FuncCastExpr, ValueExpr,
    };
    use sealdb_parser::opcode::Op;

    fn func(name: &str, args: Vec<ExprNode>) -> FuncCallExpr {
        FuncCallExpr::new(name, args, false)
    }

    fn column(name: &str) -> ExprNode {
        ExprNode::Column(ColumnNameExpr {
            corr_agg_placeholder: false,
            schema: None,
            table: None,
            name: name.to_string(),
        })
    }

    fn value(datum: Datum) -> ExprNode {
        ExprNode::Value(ValueExpr { datum })
    }

    #[test]
    fn allowlist_matches_tikv_capabilities() {
        for name in [
            "eq",
            "lt",
            "plus",
            "abs",
            "lower",
            "concat",
            "json_extract",
            "date_add",
            "uuid",
            "vec_l2_distance",
        ] {
            assert!(
                is_tikv_supported_function(name),
                "{name} should be cop-pushable"
            );
        }
        for name in [
            "greatest",
            "least",
            "interval",
            "truncate",
            "timestampdiff",
            "from_base64",
            "to_base64",
            "is_ipv4",
            "is_ipv6",
            "tan",
            "lcase",
            "ucase",
            "character_length",
            "octet_length",
            "trim",
            "locate",
            "instr",
            "json_contains_path",
            "now",
            "sleep",
        ] {
            assert!(
                !is_tikv_supported_function(name),
                "{name} should stay on the TiDB side"
            );
        }
    }

    #[test]
    fn signature_specific_capabilities() {
        // round without fractional precision pushes; round(x, d) does not.
        assert!(function_pushable(&func("round", vec![column("a")])));
        assert!(!function_pushable(&func(
            "round",
            vec![column("a"), value(Datum::I64(1))]
        )));
        // rand(col) is dispatched to RandWithSeedFirstGen; rand() and rand(1)
        // are not.
        assert!(function_pushable(&func("rand", vec![column("a")])));
        assert!(!function_pushable(&func("rand", vec![])));
        assert!(!function_pushable(&func(
            "rand",
            vec![value(Datum::I64(1))]
        )));
        // conv over a binary-literal cast stays local; normal casts push.
        let bit_cast = ExprNode::Cast(FuncCastExpr {
            expr: Box::new(value(Datum::Bit(vec![0x80]))),
            target: "SIGNED".to_string(),
            json: false,
        });
        assert!(!function_pushable(&func(
            "conv",
            vec![bit_cast, value(Datum::I64(10)), value(Datum::I64(16))]
        )));
        let int_cast = ExprNode::Cast(FuncCastExpr {
            expr: Box::new(value(Datum::I64(10))),
            target: "CHAR".to_string(),
            json: false,
        });
        assert!(function_pushable(&func(
            "conv",
            vec![int_cast, value(Datum::I64(10)), value(Datum::I64(16))]
        )));
    }

    #[test]
    fn internal_parser_wrappers_follow_underlying_capability() {
        assert!(function_pushable(&func(
            "__collate",
            vec![column("a"), value(Datum::Bytes(b"utf8mb4_bin".to_vec()))]
        )));
        assert!(function_pushable(&func(
            "__LIKE_ESCAPE",
            vec![
                column("a"),
                value(Datum::Bytes(b"x%".to_vec())),
                value(Datum::Bytes(b"\\".to_vec())),
            ]
        )));
        assert!(function_pushable(&func("isnottrue", vec![column("a")])));
        // `trim` is not in TiDB's TiKV list; directional trim lowers to this
        // wrapper and must stay local too.
        assert!(!function_pushable(&func(
            "__sealdb_trim_both",
            vec![column("a"), value(Datum::Bytes(b" ".to_vec()))]
        )));
        // `greatest`/`least` collation wrappers stay local.
        assert!(!function_pushable(&func(
            "__greatest_coll",
            vec![column("a"), column("b")]
        )));
        assert!(!function_pushable(&func(
            "__sealdb_interval",
            vec![value(Datum::I64(1)), value(Datum::Bytes(b"DAY".to_vec()))]
        )));
    }

    #[test]
    fn cop_pushable_uses_allowlist_in_predicates() {
        // A comparison wrapping a non-TiKV function stays on the TiDB side.
        let greatest = ExprNode::Binary(BinaryOpExpr {
            op: Op::Gt,
            left: Box::new(ExprNode::Func(func(
                "greatest",
                vec![column("a"), column("b")],
            ))),
            right: Box::new(value(Datum::I64(1))),
            single_cnf_item: false,
        });
        assert!(!super::super::rule_predicate_push_down::cop_pushable(
            &greatest, "t"
        ));
        let lower = ExprNode::Binary(BinaryOpExpr {
            op: Op::Eq,
            left: Box::new(ExprNode::Func(func("lower", vec![column("a")]))),
            right: Box::new(value(Datum::Bytes(b"x".to_vec()))),
            single_cnf_item: false,
        });
        assert!(super::super::rule_predicate_push_down::cop_pushable(
            &lower, "t"
        ));
    }
}
