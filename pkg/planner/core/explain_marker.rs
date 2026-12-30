//! EXPLAIN-only marker protocol (rewrite-audit AU-013 / AU-028, ADR-0014).
//!
//! Several physical plan fields (`pushed`, join `on`) still carry display
//! metadata as `Value(Bytes("<PREFIX>…"))` sentinels. The prefix catalogue
//! used to be duplicated between `pkg/planner/core/explain.rs`,
//! `pkg/planner/core/planbuilder.rs` and `pkg/executor/builder.rs`, and the
//! executor stripped them with its own ad-hoc prefix list.
//!
//! This module is the single typed definition of that protocol. ADR-0014
//! records the target state — planning nodes must not carry display-only
//! fields — and this seam lets the marker families be migrated out of the
//! execution fields one at a time without re-deriving the magic strings at
//! every call site.

use sealdb_parser::ast::expressions::ExprNode;
use sealdb_types::Datum;

/// Prefix of `COP_PROJ|<expr list>`.
pub const COP_PROJ_PREFIX: &str = "COP_PROJ|";
/// Prefix of `COP_PROJ_SEL|<proj exprs>|<sel info>`.
pub const COP_PROJ_SEL_PREFIX: &str = "COP_PROJ_SEL|";
/// Prefix of `RANGE_SEL|<sel info>|<range>[|<scan rows>]`.
pub const RANGE_SEL_PREFIX: &str = "RANGE_SEL|";
/// Prefix of `FILTER_EST|<selection est>|<scan rows>|<sel info>`.
pub const FILTER_EST_PREFIX: &str = "FILTER_EST|";
/// Prefix of `PARTIAL_SEL|<missing cols>|<sel info>`.
pub const PARTIAL_SEL_PREFIX: &str = "PARTIAL_SEL|";
/// Prefix of `MINMAX_SEL|<est>|<sel info>`.
pub const MINMAX_SEL_PREFIX: &str = "MINMAX_SEL|";
/// Prefix of `MINMAX_TOPN|<by info>|<est>|<sel info>`.
pub const MINMAX_TOPN_PREFIX: &str = "MINMAX_TOPN|";
/// Prefix of `TOPN_PUSH|<by info>|<offset>|<count>|<est>|<sel info>`.
pub const TOPN_PUSH_PREFIX: &str = "TOPN_PUSH|";

/// One parsed EXPLAIN-only marker kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExplainMarkerKind {
    CopProj,
    CopProjSel,
    RangeSel,
    FilterEst,
    PartialSel,
    MinMaxSel,
    MinMaxTopn,
    TopnPush,
}

impl ExplainMarkerKind {
    /// Classify marker text. Returns `None` for ordinary predicates.
    pub fn parse(text: &str) -> Option<Self> {
        Some(if text.starts_with(COP_PROJ_SEL_PREFIX) {
            Self::CopProjSel
        } else if text.starts_with(COP_PROJ_PREFIX) {
            Self::CopProj
        } else if text.starts_with(RANGE_SEL_PREFIX) {
            Self::RangeSel
        } else if text.starts_with(FILTER_EST_PREFIX) {
            Self::FilterEst
        } else if text.starts_with(PARTIAL_SEL_PREFIX) {
            Self::PartialSel
        } else if text.starts_with(MINMAX_SEL_PREFIX) {
            Self::MinMaxSel
        } else if text.starts_with(MINMAX_TOPN_PREFIX) {
            Self::MinMaxTopn
        } else if text.starts_with(TOPN_PUSH_PREFIX) {
            Self::TopnPush
        } else {
            return None;
        })
    }
}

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

/// `true` when `text` is an EXPLAIN-only marker rather than a predicate.
pub fn is_explain_marker_text(text: &str) -> bool {
    ExplainMarkerKind::parse(text).is_some()
}

/// `true` when `expr` is an EXPLAIN-only marker value.
pub fn is_explain_marker(expr: &ExprNode) -> bool {
    marker_text(expr).is_some_and(is_explain_marker_text)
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
    fn classifies_every_marker_family() {
        let cases: &[(&str, ExplainMarkerKind)] = &[
            ("COP_PROJ|plus(t.a, 1)", ExplainMarkerKind::CopProj),
            (
                "COP_PROJ_SEL|plus(t.a, 1)|gt(t.b, 0)",
                ExplainMarkerKind::CopProjSel,
            ),
            ("RANGE_SEL|gt(t.a, 0)|[1,3)", ExplainMarkerKind::RangeSel),
            ("FILTER_EST|10|100|gt(t.a, 0)", ExplainMarkerKind::FilterEst),
            (
                "PARTIAL_SEL|new_col|gt(t.a, 0)",
                ExplainMarkerKind::PartialSel,
            ),
            ("MINMAX_SEL|5|gt(t.a, 0)", ExplainMarkerKind::MinMaxSel),
            (
                "MINMAX_TOPN|t.a|5|gt(t.a, 0)",
                ExplainMarkerKind::MinMaxTopn,
            ),
            (
                "TOPN_PUSH|t.a|0|5|20|gt(t.a, 0)",
                ExplainMarkerKind::TopnPush,
            ),
        ];
        for (text, kind) in cases {
            assert_eq!(ExplainMarkerKind::parse(text), Some(*kind), "{text}");
            assert!(is_explain_marker_text(text), "{text}");
            assert!(is_explain_marker(&bytes_expr(text)), "{text}");
        }
    }

    #[test]
    fn ordinary_predicates_are_not_markers() {
        for text in ["gt(t.a, 0)", "1", "keep_order", "", "KEEP_ORDER_FOO"] {
            assert_eq!(ExplainMarkerKind::parse(text), None, "{text}");
            assert!(!is_explain_marker_text(text), "{text}");
        }
        assert!(!is_explain_marker(&ExprNode::Value(ValueExpr {
            datum: Datum::I64(1),
        })));
    }
}
