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

/// Marker text used when a scan keeps its key order (`keep order:true`).
pub const KEEP_ORDER: &str = "KEEP_ORDER";
/// Ordered full scan whose rows were scaled under a `LIMIT` (pseudo stats).
pub const KEEP_ORDER_PSEUDO: &str = "KEEP_ORDER_PSEUDO";
/// Descending ordered full scan.
pub const KEEP_ORDER_DESC: &str = "KEEP_ORDER_DESC";
/// Descending ordered full scan whose rows were scaled under a `LIMIT`.
pub const KEEP_ORDER_PSEUDO_DESC: &str = "KEEP_ORDER_PSEUDO_DESC";
/// Prefix of `KEEP_ORDER_PARTIAL|<desc>|<qualified col>|<len>`.
pub const KEEP_ORDER_PARTIAL_PREFIX: &str = "KEEP_ORDER_PARTIAL|";
/// Prefix of `KEEP_ORDER_SEL|<sel info>`.
pub const KEEP_ORDER_SEL_PREFIX: &str = "KEEP_ORDER_SEL|";
/// Prefix of `COP_LIMIT|<offset>|<count>[|KEEP_ORDER]`.
pub const COP_LIMIT_PREFIX: &str = "COP_LIMIT|";
/// Prefix of `COP_LIMIT_SEL|<sel est>|<limit est>|<offset>|<count>|<sel info>`.
pub const COP_LIMIT_SEL_PREFIX: &str = "COP_LIMIT_SEL|";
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
/// Prefix of `TID_SEL|<tid>`.
pub const TID_SEL_PREFIX: &str = "TID_SEL|";
/// Prefix of `TID_SEL_INFO|<tid qualified column>`.
pub const TID_SEL_INFO_PREFIX: &str = "TID_SEL_INFO|";
/// Prefix of `MINMAX_SEL|<est>|<sel info>`.
pub const MINMAX_SEL_PREFIX: &str = "MINMAX_SEL|";
/// Prefix of `MINMAX_TOPN|<by info>|<est>|<sel info>`.
pub const MINMAX_TOPN_PREFIX: &str = "MINMAX_TOPN|";
/// Prefix of `TOPN_PUSH|<by info>|<offset>|<count>|<est>|<sel info>`.
pub const TOPN_PUSH_PREFIX: &str = "TOPN_PUSH|";
/// Exact marker carried by a prefix-index lookup (`PREFIX_INDEX|`).
pub const PREFIX_INDEX: &str = "PREFIX_INDEX|";

/// One parsed EXPLAIN-only marker kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExplainMarkerKind {
    KeepOrder,
    KeepOrderPseudo,
    KeepOrderDesc,
    KeepOrderPseudoDesc,
    KeepOrderPartial,
    KeepOrderSel,
    CopLimit,
    CopLimitSel,
    CopProj,
    CopProjSel,
    RangeSel,
    FilterEst,
    PartialSel,
    TidSel,
    TidSelInfo,
    MinMaxSel,
    MinMaxTopn,
    TopnPush,
    PrefixIndex,
}

impl ExplainMarkerKind {
    /// Classify marker text. Returns `None` for ordinary predicates.
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            KEEP_ORDER => Self::KeepOrder,
            KEEP_ORDER_PSEUDO => Self::KeepOrderPseudo,
            KEEP_ORDER_DESC => Self::KeepOrderDesc,
            KEEP_ORDER_PSEUDO_DESC => Self::KeepOrderPseudoDesc,
            PREFIX_INDEX => Self::PrefixIndex,
            _ => {
                if text.starts_with(KEEP_ORDER_PARTIAL_PREFIX) {
                    Self::KeepOrderPartial
                } else if text.starts_with(KEEP_ORDER_SEL_PREFIX) {
                    Self::KeepOrderSel
                } else if text.starts_with(COP_LIMIT_SEL_PREFIX) {
                    Self::CopLimitSel
                } else if text.starts_with(COP_LIMIT_PREFIX) {
                    Self::CopLimit
                } else if text.starts_with(COP_PROJ_SEL_PREFIX) {
                    Self::CopProjSel
                } else if text.starts_with(COP_PROJ_PREFIX) {
                    Self::CopProj
                } else if text.starts_with(RANGE_SEL_PREFIX) {
                    Self::RangeSel
                } else if text.starts_with(FILTER_EST_PREFIX) {
                    Self::FilterEst
                } else if text.starts_with(PARTIAL_SEL_PREFIX) {
                    Self::PartialSel
                } else if text.starts_with(TID_SEL_PREFIX) {
                    Self::TidSel
                } else if text.starts_with(TID_SEL_INFO_PREFIX) {
                    Self::TidSelInfo
                } else if text.starts_with(MINMAX_SEL_PREFIX) {
                    Self::MinMaxSel
                } else if text.starts_with(MINMAX_TOPN_PREFIX) {
                    Self::MinMaxTopn
                } else if text.starts_with(TOPN_PUSH_PREFIX) {
                    Self::TopnPush
                } else {
                    return None;
                }
            }
        })
    }

    /// `true` for every `KEEP_ORDER*` kind (including `_SEL` / `_PARTIAL`).
    pub fn is_keep_order_family(self) -> bool {
        matches!(
            self,
            Self::KeepOrder
                | Self::KeepOrderPseudo
                | Self::KeepOrderDesc
                | Self::KeepOrderPseudoDesc
                | Self::KeepOrderPartial
                | Self::KeepOrderSel
        )
    }

    /// `true` for the bare `KEEP_ORDER` flag family: the four exact spellings
    /// plus `KEEP_ORDER_PARTIAL|…` (what an ordered scan prints as
    /// `keep order:true`; `KEEP_ORDER_SEL` carries a selection separately).
    pub fn is_keep_order_flag(self) -> bool {
        matches!(
            self,
            Self::KeepOrder
                | Self::KeepOrderPseudo
                | Self::KeepOrderDesc
                | Self::KeepOrderPseudoDesc
                | Self::KeepOrderPartial
        )
    }

    /// `true` for `COP_LIMIT|…` / `COP_LIMIT_SEL|…`.
    pub fn is_cop_limit_family(self) -> bool {
        matches!(self, Self::CopLimit | Self::CopLimitSel)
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

/// `true` when `expr` carries any `KEEP_ORDER*` marker.
pub fn is_keep_order_marker(expr: &ExprNode) -> bool {
    marker_text(expr)
        .and_then(ExplainMarkerKind::parse)
        .is_some_and(ExplainMarkerKind::is_keep_order_family)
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
            ("KEEP_ORDER", ExplainMarkerKind::KeepOrder),
            ("KEEP_ORDER_PSEUDO", ExplainMarkerKind::KeepOrderPseudo),
            ("KEEP_ORDER_DESC", ExplainMarkerKind::KeepOrderDesc),
            (
                "KEEP_ORDER_PSEUDO_DESC",
                ExplainMarkerKind::KeepOrderPseudoDesc,
            ),
            (
                "KEEP_ORDER_PARTIAL|1|t.a|3",
                ExplainMarkerKind::KeepOrderPartial,
            ),
            ("KEEP_ORDER_SEL|gt(t.a, 0)", ExplainMarkerKind::KeepOrderSel),
            ("COP_LIMIT|0|5", ExplainMarkerKind::CopLimit),
            ("COP_LIMIT|0|5|KEEP_ORDER", ExplainMarkerKind::CopLimit),
            (
                "COP_LIMIT_SEL|5|5|0|5|gt(t.a, 0)",
                ExplainMarkerKind::CopLimitSel,
            ),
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
            ("TID_SEL|tid1", ExplainMarkerKind::TidSel),
            ("TID_SEL_INFO|tid1._tidb_tid", ExplainMarkerKind::TidSelInfo),
            ("MINMAX_SEL|5|gt(t.a, 0)", ExplainMarkerKind::MinMaxSel),
            (
                "MINMAX_TOPN|t.a|5|gt(t.a, 0)",
                ExplainMarkerKind::MinMaxTopn,
            ),
            (
                "TOPN_PUSH|t.a|0|5|20|gt(t.a, 0)",
                ExplainMarkerKind::TopnPush,
            ),
            ("PREFIX_INDEX|", ExplainMarkerKind::PrefixIndex),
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
        assert!(!is_keep_order_marker(&bytes_expr("gt(t.a, 0)")));
    }

    #[test]
    fn keep_order_and_cop_limit_families() {
        assert!(ExplainMarkerKind::KeepOrder.is_keep_order_family());
        assert!(ExplainMarkerKind::KeepOrder.is_keep_order_flag());
        assert!(ExplainMarkerKind::KeepOrderSel.is_keep_order_family());
        assert!(!ExplainMarkerKind::KeepOrderSel.is_keep_order_flag());
        assert!(ExplainMarkerKind::KeepOrderPartial.is_keep_order_flag());
        assert!(ExplainMarkerKind::CopLimit.is_cop_limit_family());
        assert!(ExplainMarkerKind::CopLimitSel.is_cop_limit_family());
        assert!(!ExplainMarkerKind::CopProj.is_cop_limit_family());
        assert!(is_keep_order_marker(&bytes_expr(
            "KEEP_ORDER_PARTIAL|0|t.a|4"
        )));
        assert!(is_keep_order_marker(&bytes_expr("KEEP_ORDER_SEL|gt(a, 0)")));
    }
}
