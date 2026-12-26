use super::aggfuncs::{AggFunc, AnyValue, ApproxPercentile, JsonArrayAgg, JsonObjectAgg};
use super::func_avg::Avg;
use super::func_bit::{BitAgg, BitKind};
use super::func_count::Count;
use super::func_group_concat::GroupConcat;
use super::func_max_min::Extremum;
use super::func_sum::Sum;
use super::func_variance::{Report, VarianceAgg, VarianceKind};
use sealdb_errno::{ERR_UNKNOWN_FUNCTION, Error, Result};
use sealdb_parser::ast::expressions::{ExprNode, FuncCallExpr, ValueExpr};
use sealdb_types::Datum;
use sealdb_util::collate::CollateMode;

/// TiDB's GROUP_CONCAT warning label: the first argument qualified with the
/// current database and table (`expression__builtin.t.a`).
fn group_concat_label(func: &FuncCallExpr) -> String {
    match func.args.first() {
        Some(ExprNode::Column(col)) => {
            let db = col
                .schema
                .clone()
                .unwrap_or_else(sealdb_expression::current_db_name);
            match &col.table {
                Some(table) => format!("{db}.{table}.{}", col.name),
                None => format!("{db}.{}", col.name),
            }
        }
        Some(other) => other.text(),
        None => String::new(),
    }
}

pub fn build_agg_func(func: &FuncCallExpr, collations: &[CollateMode]) -> Result<Box<dyn AggFunc>> {
    let mut agg: Box<dyn AggFunc> = match func.name.to_ascii_uppercase().as_str() {
        "COUNT" if func.distinct => {
            let count = Count::distinct();
            let json =
                func.args.len() == 1 && sealdb_expression::evaluator::expr_is_json(&func.args[0]);
            Box::new(if json {
                count.with_json_distinct()
            } else {
                count
            })
        }
        "COUNT" => Box::new(Count::new(func.args.is_empty())),
        "GROUP_CONCAT" => Box::new(
            GroupConcat::new(func.distinct)
                .with_shape(func.separator.clone(), func.args.len())
                .with_order_dirs(func.order_by.iter().map(|(_, desc)| *desc).collect())
                .with_label(group_concat_label(func)),
        ),
        "SUM" if func.distinct => Box::new(Sum::distinct()),
        "SUM" => Box::new(Sum::default()),
        "AVG" if func.distinct => Box::new(Avg::distinct().with_arg_scale(avg_arg_scale(func))),
        "AVG" => Box::new(Avg::default().with_arg_scale(avg_arg_scale(func))),
        "MAX" if func.distinct => Box::new(Extremum::max_distinct()),
        "MAX" => Box::new(Extremum::max()),
        "MIN" if func.distinct => Box::new(Extremum::min_distinct()),
        "MIN" => Box::new(Extremum::min()),
        "BIT_AND" if func.distinct => Box::new(BitAgg::distinct(BitKind::And)),
        "BIT_AND" => Box::new(BitAgg::new(BitKind::And)),
        "BIT_OR" if func.distinct => Box::new(BitAgg::distinct(BitKind::Or)),
        "BIT_OR" => Box::new(BitAgg::new(BitKind::Or)),
        "BIT_XOR" if func.distinct => Box::new(BitAgg::distinct(BitKind::Xor)),
        "BIT_XOR" => Box::new(BitAgg::new(BitKind::Xor)),
        // TiDB rewrites `approx_count_distinct` into the estimator aggregate
        // but still prints the original name; it dedups like `count(distinct)`.
        "APPROX_COUNT_DISTINCT" => Box::new(Count::distinct()),
        // Statistical aggregates. TiDB registers `variance`/`std`/`stddev` as
        // aliases of `var_pop`/`stddev_pop`.
        "VAR_POP" | "VARIANCE" => statistical_variance(func, VarianceKind::Pop, Report::Variance),
        "VAR_SAMP" => statistical_variance(func, VarianceKind::Samp, Report::Variance),
        "STDDEV_POP" | "STD" | "STDDEV" => {
            statistical_variance(func, VarianceKind::Pop, Report::Stddev)
        }
        "STDDEV_SAMP" => statistical_variance(func, VarianceKind::Samp, Report::Stddev),
        "ANY_VALUE" => Box::new(AnyValue::new()),
        "APPROX_PERCENTILE" => Box::new(ApproxPercentile::new()),
        "JSON_ARRAYAGG" => {
            let arg = func
                .args
                .first()
                .cloned()
                .unwrap_or(ExprNode::Value(ValueExpr { datum: Datum::Null }));
            Box::new(JsonArrayAgg::new(arg))
        }
        "JSON_OBJECTAGG" => {
            let key = func
                .args
                .first()
                .cloned()
                .unwrap_or(ExprNode::Value(ValueExpr { datum: Datum::Null }));
            let value = func
                .args
                .get(1)
                .cloned()
                .unwrap_or(ExprNode::Value(ValueExpr { datum: Datum::Null }));
            Box::new(JsonObjectAgg::new(key, value))
        }
        other => {
            return Err(Error::new(
                ERR_UNKNOWN_FUNCTION,
                format!("FUNCTION {other} does not exist"),
            ));
        }
    };
    agg.set_collations(collations);
    Ok(agg)
}

/// Argument scale TiDB infers for `avg(...)` that the runtime datum doesn't
/// carry.
///
/// `nullif(<decimal>, <double>)` takes the control function's
/// `MaxDecimalScale` (`InferType4ControlFuncs`), so `avg` prints 34 digits.
fn avg_arg_scale(func: &FuncCallExpr) -> Option<i32> {
    let ExprNode::Func(nullif) = func.args.first()? else {
        return None;
    };
    if !nullif.name.eq_ignore_ascii_case("nullif") {
        return None;
    }
    let [first, second] = nullif.args.as_slice() else {
        return None;
    };
    let ExprNode::Value(ValueExpr {
        datum: Datum::Decimal(_),
    }) = first
    else {
        return None;
    };
    // Comparing the `DECIMAL` with an inexact type widens the result to the
    // maximum scale; a `DECIMAL` peer keeps the argument's own scale.
    let second_is_decimal = matches!(
        second,
        ExprNode::Value(ValueExpr {
            datum: Datum::Decimal(_),
        })
    );
    (!second_is_decimal).then_some(sealdb_types::mydecimal::MAX_DECIMAL_SCALE as i32)
}

fn statistical_variance(
    func: &FuncCallExpr,
    kind: VarianceKind,
    report: Report,
) -> Box<dyn AggFunc> {
    let agg = VarianceAgg::new(kind, report);
    Box::new(if func.distinct { agg.distinct() } else { agg })
}
