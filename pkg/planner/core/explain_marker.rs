//! Retired EXPLAIN-only marker protocol (rewrite-audit AU-013 / AU-028,
//! ADR-0014).
//!
//! Every marker family that used to travel as `Value(Bytes("<PREFIX>…"))`
//! sentinels (`KEEP_ORDER*`, `COP_LIMIT*`, `COP_PROJ*`, `COP_PROJ_SEL`,
//! `RANGE_SEL`, `FILTER_EST`, `PARTIAL_SEL`, `TID_SEL*`, `MINMAX_*`,
//! `TOPN_PUSH`, `PREFIX_INDEX`, `DATA_LIMIT_SEL`, `HYPO_MPP_TIFLASH`, and the
//! embedded `PROBE_LIMIT` encoding) has moved into structured plan fields.
//! No marker prefix remains, so the helpers stay only as a compatibility
//! shim until the remaining `pushed` bytes-text plumbing is retired.

use sealdb_parser::ast::expressions::ExprNode;
use sealdb_types::Datum;

/// The raw text of a `Value(Bytes(…))` expression, if it is one.
pub fn marker_text(expr: &ExprNode) -> Option<&str> {
    match expr {
        ExprNode::Value(value) => match &value.datum {
            Datum::Bytes(bytes) => std::str::from_utf8(bytes).ok(),
            _ => None,
        },
        _ => None,
    }
}

/// No EXPLAIN-only marker prefixes remain (ADR-0014).
pub fn is_explain_marker_text(_text: &str) -> bool {
    false
}

/// No EXPLAIN-only marker values remain (ADR-0014).
pub fn is_explain_marker(_expr: &ExprNode) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use sealdb_parser::ast::expressions::ValueExpr;

    fn bytes_expr(text: &str) -> ExprNode {
        ExprNode::Value(ValueExpr {
            datum: Datum::Bytes(text.as_bytes().to_vec()),
        })
    }

    #[test]
    fn former_marker_prefixes_are_no_longer_markers() {
        for text in [
            "COP_PROJ|plus(t.a, 1)",
            "COP_PROJ_SEL|plus(t.a, 1)|gt(t.b, 0)",
            "KEEP_ORDER_FOO",
            "RANGE_SEL|gt(t.a, 0)|[1,3)",
            "DATA_LIMIT_SEL|gt(t.a, 0)|10",
            "HYPO_MPP_TIFLASH",
        ] {
            assert!(!is_explain_marker_text(text), "{text}");
            assert!(!is_explain_marker(&bytes_expr(text)), "{text}");
        }
    }

    #[test]
    fn ordinary_predicates_are_not_markers() {
        for text in ["gt(t.a, 0)", "1", "keep_order", ""] {
            assert!(!is_explain_marker_text(text), "{text}");
        }
        assert!(!is_explain_marker(&ExprNode::Value(ValueExpr {
            datum: Datum::I64(1),
        })));
    }
}
