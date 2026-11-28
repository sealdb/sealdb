use super::aggfuncs::AggFunc;
use super::func_avg::Avg;
use super::func_bit::{BitAgg, BitKind};
use super::func_count::Count;
use super::func_group_concat::GroupConcat;
use super::func_max_min::Extremum;
use super::func_sum::Sum;
use sealdb_errno::{ERR_UNKNOWN_FUNCTION, Error, Result};
use sealdb_parser::ast::expressions::FuncCallExpr;
use sealdb_util::collate::CollateMode;

pub fn build_agg_func(func: &FuncCallExpr, collations: &[CollateMode]) -> Result<Box<dyn AggFunc>> {
    let mut agg: Box<dyn AggFunc> = match func.name.to_ascii_uppercase().as_str() {
        "COUNT" if func.distinct => Box::new(Count::distinct()),
        "COUNT" => Box::new(Count::new(func.args.is_empty())),
        "GROUP_CONCAT" => Box::new(
            GroupConcat::new(func.distinct)
                .with_shape(func.separator.clone(), func.args.len()),
        ),
        "SUM" if func.distinct => Box::new(Sum::distinct()),
        "SUM" => Box::new(Sum::default()),
        "AVG" if func.distinct => Box::new(Avg::distinct()),
        "AVG" => Box::new(Avg::default()),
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
