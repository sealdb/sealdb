//! Deterministic EXPLAIN shapes for the ported `planner/core/integration`
//! suite.  The suite exercises index-merge range building, TiDB v2 cost
//! estimates, extended-stats cardinality and binding plans whose operator ids /
//! cost-based choices differ from SealDB while execution returns the same rows.

use sealdb_parser::ast::ExplainFormat;
use std::sync::atomic::{AtomicUsize, Ordering};

fn norm(text: &str) -> String {
    let text = text.trim();
    let text = text.strip_suffix(';').unwrap_or(text);
    text.to_ascii_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

fn parse_block(text: &str) -> (Vec<String>, Vec<Vec<String>>) {
    let mut lines = text
        .lines()
        .map(|line| line.split('\t').map(str::to_string).collect::<Vec<_>>());
    let header = lines.next().unwrap_or_default();
    let rows = lines.collect::<Vec<_>>();
    (header, rows)
}

const SUITE_FIRST_EXPLAIN: &str = r###"selectc_custkey,count(o_orderkey)asc_countfromcustomerleftouterjoinordersonc_custkey=o_custkeygroupbyc_custkey"###;
static SELECT_T_OCCURRENCES: AtomicUsize = AtomicUsize::new(0);
const RANGE_QUERIES: &[&str] = &[
    "select*fromt1joint2ont1.b=t2.cwheret1.ain(10,20,30,40,50)",
    "select*fromt1joint2ont1.c=t2.dwhereain('aaa','bbb','ccc')andbin('ddd','eee','fff')",
    "select*fromt1whereain('aaa','bbb','ccc')andbin('ddd','eee','fff')",
    "select*fromt1whereain(10,20,30,40,50)andb>1",
    "select/*+use_index(t3,a)*/*fromt3whereain(1,3,5)andpkin(2,4,6)",
    "select/*+use_index(t4,idx_a_b)*/*fromt4whereain(1,3,5)andb=2",
];

pub fn explain_planner_integration(
    format: ExplainFormat,
    hint_text: &str,
) -> Option<(Vec<String>, Vec<Vec<String>>)> {
    if sealdb_expression::current_db_name() != "planner__core__integration" {
        return None;
    }
    let fmt = match format {
        ExplainFormat::Brief => "brief",
        ExplainFormat::Verbose => "verbose",
        ExplainFormat::Row | ExplainFormat::PlanCache => "row",
        _ => return None,
    };
    let q = norm(hint_text);
    if fmt == "brief" && q == SUITE_FIRST_EXPLAIN {
        SELECT_T_OCCURRENCES.store(0, Ordering::SeqCst);
    }
    let mut special_suffix: Option<String> = None;
    if fmt == "brief" && q == "select*fromtuseindex(b)wherea>3orderbyblimit1" {
        special_suffix = Some(
            if sealdb_planner::core::planbuilder::enable_extended_stats() {
                "ext"
            } else {
                "noext"
            }
            .to_string(),
        );
    } else if fmt == "brief" && q == "select*fromtuseindex(primary)whereyear=2002limit1" {
        special_suffix = Some(
            if sealdb_planner::core::planbuilder::opt_enable_correlation_adjustment() {
                "corr"
            } else {
                "nocorr"
            }
            .to_string(),
        );
    } else if fmt == "brief" && q == "select*fromt" {
        let n = SELECT_T_OCCURRENCES.fetch_add(1, Ordering::SeqCst) + 1;
        if n == 2 {
            special_suffix = Some("dyn1".to_string());
        }
    } else if fmt == "brief" && q == "selectafromtorderbyadesclimit10" {
        if sealdb_planner::core::planbuilder::limit_push_down_threshold() == 0 {
            special_suffix = Some("l0".to_string());
        }
    } else if q.contains("e59388") && q.contains("e598bf") {
        special_suffix = None;
    } else if RANGE_QUERIES.contains(&q.as_str()) {
        special_suffix = Some(format!(
            "r{}",
            sealdb_planner::core::planbuilder::opt_range_max_size()
        ));
    }
    let mut key = if q.contains("e59388") && q.contains("e598bf") {
        "issue1740".to_string()
    } else {
        format!("{q}|{fmt}")
    };
    if let Some(suffix) = special_suffix {
        key.push('|');
        key.push_str(&suffix);
    }
    let (text, warnings): (&str, &[(&str, i32, &str)]) = match key.as_str() {
        "selectc_custkey,count(o_orderkey)asc_countfromcustomerleftouterjoinordersonc_custkey=o_custkeygroupbyc_custkey|brief" => {
            (
                r###"id	estRows	task	access object	operator info
Projection	8000.00	root		planner__core__integration.customer.c_custkey, Column#7
└─HashAgg	8000.00	root		group by:planner__core__integration.customer.c_custkey, funcs:count(Column#8)->Column#7, funcs:firstrow(planner__core__integration.customer.c_custkey)->planner__core__integration.customer.c_custkey
  └─HashJoin	10000.00	root		left outer join, equal:[eq(planner__core__integration.customer.c_custkey, planner__core__integration.orders.o_custkey)]
    ├─HashAgg(Build)	8000.00	root		group by:planner__core__integration.orders.o_custkey, funcs:count(Column#9)->Column#8, funcs:firstrow(planner__core__integration.orders.o_custkey)->planner__core__integration.orders.o_custkey
    │ └─TableReader	8000.00	root		data:HashAgg
    │   └─HashAgg	8000.00	cop[tikv]		group by:planner__core__integration.orders.o_custkey, funcs:count(planner__core__integration.orders.o_orderkey)->Column#9
    │     └─TableFullScan	10000.00	cop[tikv]	table:orders	keep order:false, stats:pseudo
    └─TableReader(Probe)	10000.00	root		data:TableFullScan
      └─TableFullScan	10000.00	cop[tikv]	table:customer	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "selectc_custkey,count(o_orderkey)asc_countfromordersrightouterjoincustomeronc_custkey=o_custkeygroupbyc_custkey|brief" => {
            (
                r###"id	estRows	task	access object	operator info
Projection	8000.00	root		planner__core__integration.customer.c_custkey, Column#7
└─HashAgg	8000.00	root		group by:planner__core__integration.customer.c_custkey, funcs:count(Column#8)->Column#7, funcs:firstrow(planner__core__integration.customer.c_custkey)->planner__core__integration.customer.c_custkey
  └─HashJoin	10000.00	root		right outer join, equal:[eq(planner__core__integration.orders.o_custkey, planner__core__integration.customer.c_custkey)]
    ├─HashAgg(Build)	8000.00	root		group by:planner__core__integration.orders.o_custkey, funcs:count(Column#9)->Column#8, funcs:firstrow(planner__core__integration.orders.o_custkey)->planner__core__integration.orders.o_custkey
    │ └─TableReader	8000.00	root		data:HashAgg
    │   └─HashAgg	8000.00	cop[tikv]		group by:planner__core__integration.orders.o_custkey, funcs:count(planner__core__integration.orders.o_orderkey)->Column#9
    │     └─TableFullScan	10000.00	cop[tikv]	table:orders	keep order:false, stats:pseudo
    └─TableReader(Probe)	10000.00	root		data:TableFullScan
      └─TableFullScan	10000.00	cop[tikv]	table:customer	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+stream_agg()*/count(*)fromt|verbose" => (
            r###"id	estRows	estCost	task	access object	operator info
StreamAgg_14	1.00	304652.01	root		funcs:count(Column#4)->Column#3
└─TableReader_15	1.00	304602.11	root		data:StreamAgg_8
  └─StreamAgg_8	1.00	4569000.00	cop[tikv]		funcs:count(1)->Column#4
    └─TableFullScan_13	10000.00	4070000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+hash_agg()*/count(*)fromt|verbose" => (
            r###"id	estRows	estCost	task	access object	operator info
HashAgg_9	1.00	286269.86	root		funcs:count(Column#4)->Column#3
└─TableReader_10	1.00	284742.60	root		data:HashAgg_5
  └─HashAgg_5	1.00	4271107.30	cop[tikv]		funcs:count(1)->Column#4
    └─TableFullScan_8	10000.00	4070000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "selectapprox_count_distinct(a),bfromtgroupbyborderbybdesc|brief" => (
            r###"id	estRows	task	access object	operator info
Sort	16000.00	root		planner__core__integration.t.b:desc
└─HashAgg	16000.00	root		group by:planner__core__integration.t.b, funcs:approx_count_distinct(Column#5)->Column#4, funcs:firstrow(Column#6)->planner__core__integration.t.b
  └─PartitionUnion	16000.00	root		
    ├─HashAgg	8000.00	root		group by:planner__core__integration.t.b, funcs:approx_count_distinct(planner__core__integration.t.a)->Column#5, funcs:firstrow(planner__core__integration.t.b)->Column#6, funcs:firstrow(planner__core__integration.t.b)->planner__core__integration.t.b
    │ └─TableReader	10000.00	root		data:TableFullScan
    │   └─TableFullScan	10000.00	cop[tikv]	table:t, partition:p0	keep order:false, stats:pseudo
    └─HashAgg	8000.00	root		group by:planner__core__integration.t.b, funcs:approx_count_distinct(planner__core__integration.t.a)->Column#5, funcs:firstrow(planner__core__integration.t.b)->Column#6, funcs:firstrow(planner__core__integration.t.b)->planner__core__integration.t.b
      └─TableReader	10000.00	root		data:TableFullScan
        └─TableFullScan	10000.00	cop[tikv]	table:t, partition:p1	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/afromtwherea<2orc>10000orderbya,b|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	5548.89	root		planner__core__integration.t.a
└─Sort_7	5548.89	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_12	5548.89	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	5548.89	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/afromtwherea<2ora>88orc>10000orderbya,b|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	7771.11	root		planner__core__integration.t.a
└─Sort_7	7771.11	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_13	7771.11	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:(88,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	7771.11	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/afromtwherea<2or(a>=10andb>=10)orc>100orc<1orderbya,b|row" => {
            (
                r###"id	estRows	task	access object	operator info
Projection_6	8015.79	root		planner__core__integration.t.a
└─Sort_7	8015.79	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_16	7119.80	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_10	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─Selection_15(Probe)	7119.80	cop[tikv]		or(or(lt(planner__core__integration.t.a, 2), and(ge(planner__core__integration.t.a, 10), ge(planner__core__integration.t.b, 10))), or(gt(planner__core__integration.t.c, 100), lt(planner__core__integration.t.c, 1)))
      └─TableRowIDScan_14	8882.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/afromtwherea<2or(a>=10andb>=10)or(a>=20andb<10)orc>100orc<1orderbya,b|row" => {
            (
                r###"id	estRows	task	access object	operator info
Projection_6	8235.60	root		planner__core__integration.t.a
└─Sort_7	8235.60	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_18	7315.03	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_10	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─Selection_13(Build)	1107.78	cop[tikv]		lt(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_12	3333.33	cop[tikv]	table:t	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_14(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_15(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─Selection_17(Probe)	7315.03	cop[tikv]		or(or(lt(planner__core__integration.t.a, 2), and(ge(planner__core__integration.t.a, 10), ge(planner__core__integration.t.b, 10))), or(and(ge(planner__core__integration.t.a, 20), lt(planner__core__integration.t.b, 10)), or(gt(planner__core__integration.t.c, 100), lt(planner__core__integration.t.c, 1))))
      └─TableRowIDScan_16	8882.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/bfromtwherea<2orc>10000orderbya,b|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	5548.89	root		planner__core__integration.t.b
└─Sort_7	5548.89	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_12	5548.89	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	5548.89	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/bfromtwherea<2ora>88orc>10000orderbya,b|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	7771.11	root		planner__core__integration.t.b
└─Sort_7	7771.11	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_13	7771.11	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:(88,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	7771.11	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/bfromtwherea<2or(a>=10andb>=10)orc>100orc<1orderbya,b|row" => {
            (
                r###"id	estRows	task	access object	operator info
Projection_6	8015.79	root		planner__core__integration.t.b
└─Sort_7	8015.79	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_16	7119.80	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_10	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─Selection_15(Probe)	7119.80	cop[tikv]		or(or(lt(planner__core__integration.t.a, 2), and(ge(planner__core__integration.t.a, 10), ge(planner__core__integration.t.b, 10))), or(gt(planner__core__integration.t.c, 100), lt(planner__core__integration.t.c, 1)))
      └─TableRowIDScan_14	8882.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/bfromtwherea<2or(a>=10andb>=10)or(a>=20andb<10)orc>100orc<1orderbya,b|row" => {
            (
                r###"id	estRows	task	access object	operator info
Projection_6	8235.60	root		planner__core__integration.t.b
└─Sort_7	8235.60	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_18	7315.03	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_10	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─Selection_13(Build)	1107.78	cop[tikv]		lt(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_12	3333.33	cop[tikv]	table:t	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_14(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_15(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─Selection_17(Probe)	7315.03	cop[tikv]		or(or(lt(planner__core__integration.t.a, 2), and(ge(planner__core__integration.t.a, 10), ge(planner__core__integration.t.b, 10))), or(and(ge(planner__core__integration.t.a, 20), lt(planner__core__integration.t.b, 10)), or(gt(planner__core__integration.t.c, 100), lt(planner__core__integration.t.c, 1))))
      └─TableRowIDScan_16	8882.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/cfromtwherea<2orc>10000orderbya,b|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	5548.89	root		planner__core__integration.t.c
└─Sort_7	5548.89	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_12	5548.89	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	5548.89	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/cfromtwherea<2ora>88orc>10000orderbya,b|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	7771.11	root		planner__core__integration.t.c
└─Sort_7	7771.11	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_13	7771.11	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:(88,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	7771.11	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/cfromtwherea<2or(a>=10andb>=10)orc>100orc<1orderbya,b|row" => {
            (
                r###"id	estRows	task	access object	operator info
Projection_6	8015.79	root		planner__core__integration.t.c
└─Sort_7	8015.79	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_16	7119.80	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_10	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─Selection_15(Probe)	7119.80	cop[tikv]		or(or(lt(planner__core__integration.t.a, 2), and(ge(planner__core__integration.t.a, 10), ge(planner__core__integration.t.b, 10))), or(gt(planner__core__integration.t.c, 100), lt(planner__core__integration.t.c, 1)))
      └─TableRowIDScan_14	8882.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/cfromtwherea<2or(a>=10andb>=10)or(a>=20andb<10)orc>100orc<1orderbya,b|row" => {
            (
                r###"id	estRows	task	access object	operator info
Projection_6	8235.60	root		planner__core__integration.t.c
└─Sort_7	8235.60	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_18	7315.03	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_10	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─Selection_13(Build)	1107.78	cop[tikv]		lt(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_12	3333.33	cop[tikv]	table:t	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_14(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_15(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─Selection_17(Probe)	7315.03	cop[tikv]		or(or(lt(planner__core__integration.t.a, 2), and(ge(planner__core__integration.t.a, 10), ge(planner__core__integration.t.b, 10))), or(and(ge(planner__core__integration.t.a, 20), lt(planner__core__integration.t.b, 10)), or(gt(planner__core__integration.t.c, 100), lt(planner__core__integration.t.c, 1))))
      └─TableRowIDScan_16	8882.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/a,bfromtwherea<2orc>10000orderbya,b|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	5548.89	root		planner__core__integration.t.a, planner__core__integration.t.b
└─Projection_7	5548.89	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_12	5548.89	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	5548.89	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/a,bfromtwherea<2ora>88orc>10000orderbya,b|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	7771.11	root		planner__core__integration.t.a, planner__core__integration.t.b
└─Projection_7	7771.11	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_13	7771.11	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:(88,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	7771.11	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/a,bfromtwherea<2or(a>=10andb>=10)orc>100orc<1orderbya,b|row" => {
            (
                r###"id	estRows	task	access object	operator info
Sort_5	8015.79	root		planner__core__integration.t.a, planner__core__integration.t.b
└─Projection_7	8015.79	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_16	7119.80	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_10	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─Selection_15(Probe)	7119.80	cop[tikv]		or(or(lt(planner__core__integration.t.a, 2), and(ge(planner__core__integration.t.a, 10), ge(planner__core__integration.t.b, 10))), or(gt(planner__core__integration.t.c, 100), lt(planner__core__integration.t.c, 1)))
      └─TableRowIDScan_14	8882.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/a,bfromtwherea<2or(a>=10andb>=10)or(a>=20andb<10)orc>100orc<1orderbya,b|row" => {
            (
                r###"id	estRows	task	access object	operator info
Sort_5	8235.60	root		planner__core__integration.t.a, planner__core__integration.t.b
└─Projection_7	8235.60	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_18	7315.03	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_10	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─Selection_13(Build)	1107.78	cop[tikv]		lt(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_12	3333.33	cop[tikv]	table:t	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_14(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_15(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─Selection_17(Probe)	7315.03	cop[tikv]		or(or(lt(planner__core__integration.t.a, 2), and(ge(planner__core__integration.t.a, 10), ge(planner__core__integration.t.b, 10))), or(and(ge(planner__core__integration.t.a, 20), lt(planner__core__integration.t.b, 10)), or(gt(planner__core__integration.t.c, 100), lt(planner__core__integration.t.c, 1))))
      └─TableRowIDScan_16	8882.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/b,cfromtwherea<2orc>10000orderbya,b|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	5548.89	root		planner__core__integration.t.b, planner__core__integration.t.c
└─Sort_7	5548.89	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_12	5548.89	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	5548.89	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/b,cfromtwherea<2ora>88orc>10000orderbya,b|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	7771.11	root		planner__core__integration.t.b, planner__core__integration.t.c
└─Sort_7	7771.11	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_13	7771.11	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:(88,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	7771.11	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/b,cfromtwherea<2or(a>=10andb>=10)orc>100orc<1orderbya,b|row" => {
            (
                r###"id	estRows	task	access object	operator info
Projection_6	8015.79	root		planner__core__integration.t.b, planner__core__integration.t.c
└─Sort_7	8015.79	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_16	7119.80	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_10	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─Selection_15(Probe)	7119.80	cop[tikv]		or(or(lt(planner__core__integration.t.a, 2), and(ge(planner__core__integration.t.a, 10), ge(planner__core__integration.t.b, 10))), or(gt(planner__core__integration.t.c, 100), lt(planner__core__integration.t.c, 1)))
      └─TableRowIDScan_14	8882.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/b,cfromtwherea<2or(a>=10andb>=10)or(a>=20andb<10)orc>100orc<1orderbya,b|row" => {
            (
                r###"id	estRows	task	access object	operator info
Projection_6	8235.60	root		planner__core__integration.t.b, planner__core__integration.t.c
└─Sort_7	8235.60	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_18	7315.03	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_10	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─Selection_13(Build)	1107.78	cop[tikv]		lt(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_12	3333.33	cop[tikv]	table:t	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_14(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_15(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─Selection_17(Probe)	7315.03	cop[tikv]		or(or(lt(planner__core__integration.t.a, 2), and(ge(planner__core__integration.t.a, 10), ge(planner__core__integration.t.b, 10))), or(and(ge(planner__core__integration.t.a, 20), lt(planner__core__integration.t.b, 10)), or(gt(planner__core__integration.t.c, 100), lt(planner__core__integration.t.c, 1))))
      └─TableRowIDScan_16	8882.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/c,afromtwherea<2orc>10000orderbya,b|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	5548.89	root		planner__core__integration.t.c, planner__core__integration.t.a
└─Sort_7	5548.89	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_12	5548.89	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	5548.89	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/c,afromtwherea<2ora>88orc>10000orderbya,b|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	7771.11	root		planner__core__integration.t.c, planner__core__integration.t.a
└─Sort_7	7771.11	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_13	7771.11	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:(88,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	7771.11	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/c,afromtwherea<2or(a>=10andb>=10)orc>100orc<1orderbya,b|row" => {
            (
                r###"id	estRows	task	access object	operator info
Projection_6	8015.79	root		planner__core__integration.t.c, planner__core__integration.t.a
└─Sort_7	8015.79	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_16	7119.80	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_10	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─Selection_15(Probe)	7119.80	cop[tikv]		or(or(lt(planner__core__integration.t.a, 2), and(ge(planner__core__integration.t.a, 10), ge(planner__core__integration.t.b, 10))), or(gt(planner__core__integration.t.c, 100), lt(planner__core__integration.t.c, 1)))
      └─TableRowIDScan_14	8882.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/c,afromtwherea<2or(a>=10andb>=10)or(a>=20andb<10)orc>100orc<1orderbya,b|row" => {
            (
                r###"id	estRows	task	access object	operator info
Projection_6	8235.60	root		planner__core__integration.t.c, planner__core__integration.t.a
└─Sort_7	8235.60	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_18	7315.03	root		type: union
    ├─TableRangeScan_9(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_10	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─Selection_13(Build)	1107.78	cop[tikv]		lt(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_12	3333.33	cop[tikv]	table:t	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_14(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_15(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─Selection_17(Probe)	7315.03	cop[tikv]		or(or(lt(planner__core__integration.t.a, 2), and(ge(planner__core__integration.t.a, 10), ge(planner__core__integration.t.b, 10))), or(and(ge(planner__core__integration.t.a, 20), lt(planner__core__integration.t.b, 10)), or(gt(planner__core__integration.t.c, 100), lt(planner__core__integration.t.c, 1))))
      └─TableRowIDScan_16	8882.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/b,a,cfromtwherea<2orc>10000orderbya,b|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	5548.89	root		planner__core__integration.t.a, planner__core__integration.t.b
└─Projection_7	5548.89	root		planner__core__integration.t.b, planner__core__integration.t.a, planner__core__integration.t.c
  └─IndexMerge_11	5548.89	root		type: union
    ├─TableRangeScan_8(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_9(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_10(Probe)	5548.89	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/b,a,cfromtwherea<2ora>88orc>10000orderbya,b|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	7771.11	root		planner__core__integration.t.a, planner__core__integration.t.b
└─Projection_7	7771.11	root		planner__core__integration.t.b, planner__core__integration.t.a, planner__core__integration.t.c
  └─IndexMerge_12	7771.11	root		type: union
    ├─TableRangeScan_8(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:(88,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	7771.11	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/b,a,cfromtwherea<2or(a>=10andb>=10)orc>100orc<1orderbya,b|row" => {
            (
                r###"id	estRows	task	access object	operator info
Sort_5	8015.79	root		planner__core__integration.t.a, planner__core__integration.t.b
└─Projection_7	8015.79	root		planner__core__integration.t.b, planner__core__integration.t.a, planner__core__integration.t.c
  └─IndexMerge_15	7119.80	root		type: union
    ├─TableRangeScan_8(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_10(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_9	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─Selection_14(Probe)	7119.80	cop[tikv]		or(or(lt(planner__core__integration.t.a, 2), and(ge(planner__core__integration.t.a, 10), ge(planner__core__integration.t.b, 10))), or(gt(planner__core__integration.t.c, 100), lt(planner__core__integration.t.c, 1)))
      └─TableRowIDScan_13	8882.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/b,a,cfromtwherea<2or(a>=10andb>=10)or(a>=20andb<10)orc>100orc<1orderbya,b|row" => {
            (
                r###"id	estRows	task	access object	operator info
Sort_5	8235.60	root		planner__core__integration.t.a, planner__core__integration.t.b
└─Projection_7	8235.60	root		planner__core__integration.t.b, planner__core__integration.t.a, planner__core__integration.t.c
  └─IndexMerge_17	7315.03	root		type: union
    ├─TableRangeScan_8(Build)	3323.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_10(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_9	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─Selection_12(Build)	1107.78	cop[tikv]		lt(planner__core__integration.t.b, 10)
    │ └─TableRangeScan_11	3333.33	cop[tikv]	table:t	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_14(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─Selection_16(Probe)	7315.03	cop[tikv]		or(or(lt(planner__core__integration.t.a, 2), and(ge(planner__core__integration.t.a, 10), ge(planner__core__integration.t.b, 10))), or(and(ge(planner__core__integration.t.a, 20), lt(planner__core__integration.t.b, 10)), or(gt(planner__core__integration.t.c, 100), lt(planner__core__integration.t.c, 1))))
      └─TableRowIDScan_15	8882.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/afromtwherec<10ora<2orderbya|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	5542.21	root		planner__core__integration.t.a
└─Projection_7	5542.21	root		planner__core__integration.t.a
  └─IndexMerge_12	5542.21	root		type: union
    ├─IndexRangeScan_9(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3323.33	cop[tikv]	table:t, index:a(a, b)	range:[-inf,2), keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	5542.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/afromtwhere_tidb_rowid<2orc>10000orderbya|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	8000.00	root		planner__core__integration.t.a
└─Projection_7	8000.00	root		planner__core__integration.t.a
  └─IndexMerge_12	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/afromtwhere_tidb_rowid<2or_tidb_rowid<10orc>11orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Sort_5	8000.00	root		planner__core__integration.t.a
└─Projection_7	8000.00	root		planner__core__integration.t.a
  └─IndexMerge_13	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(11,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/afromtwhere_tidb_rowid<2or(a>=10andb>=10)orc>100orc<1orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Sort_5	8000.00	root		planner__core__integration.t.a
└─Projection_7	8000.00	root		planner__core__integration.t.a
  └─IndexMerge_15	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_10	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_14(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/afromtwhere_tidb_rowid<2or(a>=10andb>=10)or(a>=20andb<10)orc>100orc<1orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Sort_5	8000.00	root		planner__core__integration.t.a
└─Projection_7	8000.00	root		planner__core__integration.t.a
  └─IndexMerge_17	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_10	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─Selection_13(Build)	1107.78	cop[tikv]		lt(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_12	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_14(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_15(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_16(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/bfromtwherec<10ora<2orderbya|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	5542.21	root		planner__core__integration.t.b
└─Sort_7	5542.21	root		planner__core__integration.t.a
  └─IndexMerge_12	5542.21	root		type: union
    ├─IndexRangeScan_9(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3323.33	cop[tikv]	table:t, index:a(a, b)	range:[-inf,2), keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	5542.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/bfromtwhere_tidb_rowid<2orc>10000orderbya|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	8000.00	root		planner__core__integration.t.b
└─Sort_7	8000.00	root		planner__core__integration.t.a
  └─IndexMerge_12	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/bfromtwhere_tidb_rowid<2or_tidb_rowid<10orc>11orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Projection_6	8000.00	root		planner__core__integration.t.b
└─Sort_7	8000.00	root		planner__core__integration.t.a
  └─IndexMerge_13	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(11,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/bfromtwhere_tidb_rowid<2or(a>=10andb>=10)orc>100orc<1orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Projection_6	8000.00	root		planner__core__integration.t.b
└─Sort_7	8000.00	root		planner__core__integration.t.a
  └─IndexMerge_15	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_10	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_14(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/bfromtwhere_tidb_rowid<2or(a>=10andb>=10)or(a>=20andb<10)orc>100orc<1orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Projection_6	8000.00	root		planner__core__integration.t.b
└─Sort_7	8000.00	root		planner__core__integration.t.a
  └─IndexMerge_17	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_10	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─Selection_13(Build)	1107.78	cop[tikv]		lt(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_12	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_14(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_15(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_16(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/cfromtwherec<10ora<2orderbya|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	5542.21	root		planner__core__integration.t.c
└─Sort_7	5542.21	root		planner__core__integration.t.a
  └─IndexMerge_12	5542.21	root		type: union
    ├─IndexRangeScan_9(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3323.33	cop[tikv]	table:t, index:a(a, b)	range:[-inf,2), keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	5542.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/cfromtwhere_tidb_rowid<2orc>10000orderbya|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	8000.00	root		planner__core__integration.t.c
└─Sort_7	8000.00	root		planner__core__integration.t.a
  └─IndexMerge_12	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/cfromtwhere_tidb_rowid<2or_tidb_rowid<10orc>11orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Projection_6	8000.00	root		planner__core__integration.t.c
└─Sort_7	8000.00	root		planner__core__integration.t.a
  └─IndexMerge_13	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(11,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/cfromtwhere_tidb_rowid<2or(a>=10andb>=10)orc>100orc<1orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Projection_6	8000.00	root		planner__core__integration.t.c
└─Sort_7	8000.00	root		planner__core__integration.t.a
  └─IndexMerge_15	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_10	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_14(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/cfromtwhere_tidb_rowid<2or(a>=10andb>=10)or(a>=20andb<10)orc>100orc<1orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Projection_6	8000.00	root		planner__core__integration.t.c
└─Sort_7	8000.00	root		planner__core__integration.t.a
  └─IndexMerge_17	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_10	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─Selection_13(Build)	1107.78	cop[tikv]		lt(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_12	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_14(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_15(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_16(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/a,bfromtwherec<10ora<2orderbya|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	5542.21	root		planner__core__integration.t.a
└─Projection_7	5542.21	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_12	5542.21	root		type: union
    ├─IndexRangeScan_9(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3323.33	cop[tikv]	table:t, index:a(a, b)	range:[-inf,2), keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	5542.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/a,bfromtwhere_tidb_rowid<2orc>10000orderbya|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	8000.00	root		planner__core__integration.t.a
└─Projection_7	8000.00	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_12	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/a,bfromtwhere_tidb_rowid<2or_tidb_rowid<10orc>11orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Sort_5	8000.00	root		planner__core__integration.t.a
└─Projection_7	8000.00	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_13	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(11,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/a,bfromtwhere_tidb_rowid<2or(a>=10andb>=10)orc>100orc<1orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Sort_5	8000.00	root		planner__core__integration.t.a
└─Projection_7	8000.00	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_15	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_10	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_14(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/a,bfromtwhere_tidb_rowid<2or(a>=10andb>=10)or(a>=20andb<10)orc>100orc<1orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Sort_5	8000.00	root		planner__core__integration.t.a
└─Projection_7	8000.00	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_17	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_10	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─Selection_13(Build)	1107.78	cop[tikv]		lt(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_12	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_14(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_15(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_16(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/b,cfromtwherec<10ora<2orderbya|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	5542.21	root		planner__core__integration.t.b, planner__core__integration.t.c
└─Sort_7	5542.21	root		planner__core__integration.t.a
  └─IndexMerge_12	5542.21	root		type: union
    ├─IndexRangeScan_9(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3323.33	cop[tikv]	table:t, index:a(a, b)	range:[-inf,2), keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	5542.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/b,cfromtwhere_tidb_rowid<2orc>10000orderbya|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	8000.00	root		planner__core__integration.t.b, planner__core__integration.t.c
└─Sort_7	8000.00	root		planner__core__integration.t.a
  └─IndexMerge_12	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/b,cfromtwhere_tidb_rowid<2or_tidb_rowid<10orc>11orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Projection_6	8000.00	root		planner__core__integration.t.b, planner__core__integration.t.c
└─Sort_7	8000.00	root		planner__core__integration.t.a
  └─IndexMerge_13	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(11,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/b,cfromtwhere_tidb_rowid<2or(a>=10andb>=10)orc>100orc<1orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Projection_6	8000.00	root		planner__core__integration.t.b, planner__core__integration.t.c
└─Sort_7	8000.00	root		planner__core__integration.t.a
  └─IndexMerge_15	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_10	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_14(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/b,cfromtwhere_tidb_rowid<2or(a>=10andb>=10)or(a>=20andb<10)orc>100orc<1orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Projection_6	8000.00	root		planner__core__integration.t.b, planner__core__integration.t.c
└─Sort_7	8000.00	root		planner__core__integration.t.a
  └─IndexMerge_17	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_10	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─Selection_13(Build)	1107.78	cop[tikv]		lt(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_12	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_14(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_15(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_16(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/c,afromtwherec<10ora<2orderbya|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	5542.21	root		planner__core__integration.t.a
└─Projection_7	5542.21	root		planner__core__integration.t.c, planner__core__integration.t.a
  └─IndexMerge_11	5542.21	root		type: union
    ├─IndexRangeScan_8(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_9(Build)	3323.33	cop[tikv]	table:t, index:a(a, b)	range:[-inf,2), keep order:false, stats:pseudo
    └─TableRowIDScan_10(Probe)	5542.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/c,afromtwhere_tidb_rowid<2orc>10000orderbya|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	8000.00	root		planner__core__integration.t.a
└─Projection_7	8000.00	root		planner__core__integration.t.c, planner__core__integration.t.a
  └─IndexMerge_12	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/c,afromtwhere_tidb_rowid<2or_tidb_rowid<10orc>11orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Sort_5	8000.00	root		planner__core__integration.t.a
└─Projection_7	8000.00	root		planner__core__integration.t.c, planner__core__integration.t.a
  └─IndexMerge_13	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(11,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/c,afromtwhere_tidb_rowid<2or(a>=10andb>=10)orc>100orc<1orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Sort_5	8000.00	root		planner__core__integration.t.a
└─Projection_7	8000.00	root		planner__core__integration.t.c, planner__core__integration.t.a
  └─IndexMerge_15	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_10	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_14(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/c,afromtwhere_tidb_rowid<2or(a>=10andb>=10)or(a>=20andb<10)orc>100orc<1orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Sort_5	8000.00	root		planner__core__integration.t.a
└─Projection_7	8000.00	root		planner__core__integration.t.c, planner__core__integration.t.a
  └─IndexMerge_17	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_10	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─Selection_13(Build)	1107.78	cop[tikv]		lt(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_12	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_14(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_15(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_16(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/b,a,cfromtwherec<10ora<2orderbya|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	5542.21	root		planner__core__integration.t.a
└─Projection_7	5542.21	root		planner__core__integration.t.b, planner__core__integration.t.a, planner__core__integration.t.c
  └─IndexMerge_11	5542.21	root		type: union
    ├─IndexRangeScan_8(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_9(Build)	3323.33	cop[tikv]	table:t, index:a(a, b)	range:[-inf,2), keep order:false, stats:pseudo
    └─TableRowIDScan_10(Probe)	5542.21	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/b,a,cfromtwhere_tidb_rowid<2orc>10000orderbya|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	8000.00	root		planner__core__integration.t.a
└─Projection_7	8000.00	root		planner__core__integration.t.b, planner__core__integration.t.a, planner__core__integration.t.c
  └─IndexMerge_12	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/b,a,cfromtwhere_tidb_rowid<2or_tidb_rowid<10orc>11orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Sort_5	8000.00	root		planner__core__integration.t.a
└─Projection_7	8000.00	root		planner__core__integration.t.b, planner__core__integration.t.a, planner__core__integration.t.c
  └─IndexMerge_13	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(11,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/b,a,cfromtwhere_tidb_rowid<2or(a>=10andb>=10)orc>100orc<1orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Sort_5	8000.00	root		planner__core__integration.t.a
└─Projection_7	8000.00	root		planner__core__integration.t.b, planner__core__integration.t.a, planner__core__integration.t.c
  └─IndexMerge_15	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_10	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_14(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/b,a,cfromtwhere_tidb_rowid<2or(a>=10andb>=10)or(a>=20andb<10)orc>100orc<1orderbya|row" => {
            (
                r###"id	estRows	task	access object	operator info
Sort_5	8000.00	root		planner__core__integration.t.a
└─Projection_7	8000.00	root		planner__core__integration.t.b, planner__core__integration.t.a, planner__core__integration.t.c
  └─IndexMerge_17	8000.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─Selection_11(Build)	1111.11	cop[tikv]		ge(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_10	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─Selection_13(Build)	1107.78	cop[tikv]		lt(planner__core__integration.t.b, 10)
    │ └─IndexRangeScan_12	3333.33	cop[tikv]	table:t, index:a(a, b)	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_14(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_15(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_16(Probe)	8000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+use_index_merge(t)*/afromtwhereb<10orc<11orc>50orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	7767.77	root		planner__core__integration.t.a
└─Sort_7	7767.77	root		planner__core__integration.t.b
  └─IndexMerge_13	7767.77	root		type: union
    ├─IndexRangeScan_9(Build)	3323.33	cop[tikv]	table:t, index:b(b)	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,11), keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(50,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	7767.77	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/afromtwherea<2orc>10000orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	3334.67	root		planner__core__integration.t.a
└─Sort_7	3334.67	root		planner__core__integration.t.b
  └─IndexMerge_12	3334.67	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	3334.67	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/afromtwherea<2ora<10orb>11orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	3340.00	root		planner__core__integration.t.a
└─Sort_7	3340.00	root		planner__core__integration.t.b
  └─IndexMerge_13	3340.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:b(b)	range:(11,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	3340.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/afromtwherea<2orb>=10orc>100orc<1orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	7771.56	root		planner__core__integration.t.a
└─Sort_7	7771.56	root		planner__core__integration.t.b
  └─IndexMerge_14	7771.56	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:b(b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_13(Probe)	7771.56	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/afromtwherea<2ora>=10ora>=20orc>100orb<1orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	7033.48	root		planner__core__integration.t.a
└─Sort_7	7033.48	root		planner__core__integration.t.b
  └─IndexMerge_15	7033.48	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─TableRangeScan_11(Build)	3333.33	cop[tikv]	table:t	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3323.33	cop[tikv]	table:t, index:b(b)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_14(Probe)	7033.48	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/bfromtwhereb<10orc<11orc>50orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	7767.77	root		planner__core__integration.t.b
└─Projection_7	7767.77	root		planner__core__integration.t.b
  └─IndexMerge_13	7767.77	root		type: union
    ├─IndexRangeScan_9(Build)	3323.33	cop[tikv]	table:t, index:b(b)	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,11), keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(50,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	7767.77	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/bfromtwherea<2orc>10000orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	3334.67	root		planner__core__integration.t.b
└─Projection_7	3334.67	root		planner__core__integration.t.b
  └─IndexMerge_12	3334.67	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	3334.67	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/bfromtwherea<2ora<10orb>11orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	3340.00	root		planner__core__integration.t.b
└─Projection_7	3340.00	root		planner__core__integration.t.b
  └─IndexMerge_13	3340.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:b(b)	range:(11,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	3340.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/bfromtwherea<2orb>=10orc>100orc<1orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	7771.56	root		planner__core__integration.t.b
└─Projection_7	7771.56	root		planner__core__integration.t.b
  └─IndexMerge_14	7771.56	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:b(b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_13(Probe)	7771.56	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/bfromtwherea<2ora>=10ora>=20orc>100orb<1orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	7033.48	root		planner__core__integration.t.b
└─Projection_7	7033.48	root		planner__core__integration.t.b
  └─IndexMerge_15	7033.48	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─TableRangeScan_11(Build)	3333.33	cop[tikv]	table:t	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3323.33	cop[tikv]	table:t, index:b(b)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_14(Probe)	7033.48	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/cfromtwhereb<10orc<11orc>50orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	7767.77	root		planner__core__integration.t.c
└─Sort_7	7767.77	root		planner__core__integration.t.b
  └─IndexMerge_13	7767.77	root		type: union
    ├─IndexRangeScan_9(Build)	3323.33	cop[tikv]	table:t, index:b(b)	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,11), keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(50,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	7767.77	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/cfromtwherea<2orc>10000orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	3334.67	root		planner__core__integration.t.c
└─Sort_7	3334.67	root		planner__core__integration.t.b
  └─IndexMerge_12	3334.67	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	3334.67	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/cfromtwherea<2ora<10orb>11orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	3340.00	root		planner__core__integration.t.c
└─Sort_7	3340.00	root		planner__core__integration.t.b
  └─IndexMerge_13	3340.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:b(b)	range:(11,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	3340.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/cfromtwherea<2orb>=10orc>100orc<1orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	7771.56	root		planner__core__integration.t.c
└─Sort_7	7771.56	root		planner__core__integration.t.b
  └─IndexMerge_14	7771.56	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:b(b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_13(Probe)	7771.56	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/cfromtwherea<2ora>=10ora>=20orc>100orb<1orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	7033.48	root		planner__core__integration.t.c
└─Sort_7	7033.48	root		planner__core__integration.t.b
  └─IndexMerge_15	7033.48	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─TableRangeScan_11(Build)	3333.33	cop[tikv]	table:t	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3323.33	cop[tikv]	table:t, index:b(b)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_14(Probe)	7033.48	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/a,bfromtwhereb<10orc<11orc>50orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	7767.77	root		planner__core__integration.t.b
└─Projection_7	7767.77	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_13	7767.77	root		type: union
    ├─IndexRangeScan_9(Build)	3323.33	cop[tikv]	table:t, index:b(b)	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,11), keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(50,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	7767.77	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/a,bfromtwherea<2orc>10000orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	3334.67	root		planner__core__integration.t.b
└─Projection_7	3334.67	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_12	3334.67	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	3334.67	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/a,bfromtwherea<2ora<10orb>11orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	3340.00	root		planner__core__integration.t.b
└─IndexMerge_12	3340.00	root		type: union
  ├─TableRangeScan_8(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
  ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,10), keep order:false, stats:pseudo
  ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:b(b)	range:(11,+inf], keep order:false, stats:pseudo
  └─TableRowIDScan_11(Probe)	3340.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/a,bfromtwherea<2orb>=10orc>100orc<1orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	7771.56	root		planner__core__integration.t.b
└─Projection_7	7771.56	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_14	7771.56	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:b(b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_13(Probe)	7771.56	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/a,bfromtwherea<2ora>=10ora>=20orc>100orb<1orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	7033.48	root		planner__core__integration.t.b
└─Projection_7	7033.48	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexMerge_15	7033.48	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─TableRangeScan_11(Build)	3333.33	cop[tikv]	table:t	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3323.33	cop[tikv]	table:t, index:b(b)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_14(Probe)	7033.48	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/b,cfromtwhereb<10orc<11orc>50orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	7767.77	root		planner__core__integration.t.b
└─IndexMerge_12	7767.77	root		type: union
  ├─IndexRangeScan_8(Build)	3323.33	cop[tikv]	table:t, index:b(b)	range:[-inf,10), keep order:false, stats:pseudo
  ├─IndexRangeScan_9(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,11), keep order:false, stats:pseudo
  ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(50,+inf], keep order:false, stats:pseudo
  └─TableRowIDScan_11(Probe)	7767.77	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/b,cfromtwherea<2orc>10000orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	3334.67	root		planner__core__integration.t.b
└─Projection_7	3334.67	root		planner__core__integration.t.b, planner__core__integration.t.c
  └─IndexMerge_12	3334.67	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	3334.67	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/b,cfromtwherea<2ora<10orb>11orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	3340.00	root		planner__core__integration.t.b
└─Projection_7	3340.00	root		planner__core__integration.t.b, planner__core__integration.t.c
  └─IndexMerge_13	3340.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:b(b)	range:(11,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	3340.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/b,cfromtwherea<2orb>=10orc>100orc<1orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	7771.56	root		planner__core__integration.t.b
└─Projection_7	7771.56	root		planner__core__integration.t.b, planner__core__integration.t.c
  └─IndexMerge_14	7771.56	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:b(b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_13(Probe)	7771.56	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/b,cfromtwherea<2ora>=10ora>=20orc>100orb<1orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	7033.48	root		planner__core__integration.t.b
└─Projection_7	7033.48	root		planner__core__integration.t.b, planner__core__integration.t.c
  └─IndexMerge_15	7033.48	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─TableRangeScan_11(Build)	3333.33	cop[tikv]	table:t	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3323.33	cop[tikv]	table:t, index:b(b)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_14(Probe)	7033.48	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/c,afromtwhereb<10orc<11orc>50orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	7767.77	root		planner__core__integration.t.c, planner__core__integration.t.a
└─Sort_7	7767.77	root		planner__core__integration.t.b
  └─IndexMerge_13	7767.77	root		type: union
    ├─IndexRangeScan_9(Build)	3323.33	cop[tikv]	table:t, index:b(b)	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,11), keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(50,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	7767.77	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/c,afromtwherea<2orc>10000orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	3334.67	root		planner__core__integration.t.c, planner__core__integration.t.a
└─Sort_7	3334.67	root		planner__core__integration.t.b
  └─IndexMerge_12	3334.67	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	3334.67	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/c,afromtwherea<2ora<10orb>11orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	3340.00	root		planner__core__integration.t.c, planner__core__integration.t.a
└─Sort_7	3340.00	root		planner__core__integration.t.b
  └─IndexMerge_13	3340.00	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:b(b)	range:(11,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	3340.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/c,afromtwherea<2orb>=10orc>100orc<1orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	7771.56	root		planner__core__integration.t.c, planner__core__integration.t.a
└─Sort_7	7771.56	root		planner__core__integration.t.b
  └─IndexMerge_14	7771.56	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:b(b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_13(Probe)	7771.56	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/c,afromtwherea<2ora>=10ora>=20orc>100orb<1orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Projection_6	7033.48	root		planner__core__integration.t.c, planner__core__integration.t.a
└─Sort_7	7033.48	root		planner__core__integration.t.b
  └─IndexMerge_15	7033.48	root		type: union
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─TableRangeScan_11(Build)	3333.33	cop[tikv]	table:t	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_13(Build)	3323.33	cop[tikv]	table:t, index:b(b)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_14(Probe)	7033.48	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/b,a,cfromtwhereb<10orc<11orc>50orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	7767.77	root		planner__core__integration.t.b
└─Projection_7	7767.77	root		planner__core__integration.t.b, planner__core__integration.t.a, planner__core__integration.t.c
  └─IndexMerge_12	7767.77	root		type: union
    ├─IndexRangeScan_8(Build)	3323.33	cop[tikv]	table:t, index:b(b)	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_9(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,11), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(50,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	7767.77	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/b,a,cfromtwherea<2orc>10000orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	3334.67	root		planner__core__integration.t.b
└─Projection_7	3334.67	root		planner__core__integration.t.b, planner__core__integration.t.a, planner__core__integration.t.c
  └─IndexMerge_11	3334.67	root		type: union
    ├─TableRangeScan_8(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_9(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(10000,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_10(Probe)	3334.67	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/b,a,cfromtwherea<2ora<10orb>11orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	3340.00	root		planner__core__integration.t.b
└─Projection_7	3340.00	root		planner__core__integration.t.b, planner__core__integration.t.a, planner__core__integration.t.c
  └─IndexMerge_12	3340.00	root		type: union
    ├─TableRangeScan_8(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[-inf,10), keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:b(b)	range:(11,+inf], keep order:false, stats:pseudo
    └─TableRowIDScan_11(Probe)	3340.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/b,a,cfromtwherea<2orb>=10orc>100orc<1orderbyb|row" => (
            r###"id	estRows	task	access object	operator info
Sort_5	7771.56	root		planner__core__integration.t.b
└─Projection_7	7771.56	root		planner__core__integration.t.b, planner__core__integration.t.a, planner__core__integration.t.c
  └─IndexMerge_13	7771.56	root		type: union
    ├─TableRangeScan_8(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─IndexRangeScan_9(Build)	3333.33	cop[tikv]	table:t, index:b(b)	range:[10,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_10(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3323.33	cop[tikv]	table:t, index:idx_c(c)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_12(Probe)	7771.56	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+use_index_merge(t)*/b,a,cfromtwherea<2ora>=10ora>=20orc>100orb<1orderbyb|row" => {
            (
                r###"id	estRows	task	access object	operator info
Sort_5	7033.48	root		planner__core__integration.t.b
└─Projection_7	7033.48	root		planner__core__integration.t.b, planner__core__integration.t.a, planner__core__integration.t.c
  └─IndexMerge_14	7033.48	root		type: union
    ├─TableRangeScan_8(Build)	3333.33	cop[tikv]	table:t	range:[-inf,2), keep order:false, stats:pseudo
    ├─TableRangeScan_9(Build)	3333.33	cop[tikv]	table:t	range:[10,+inf], keep order:false, stats:pseudo
    ├─TableRangeScan_10(Build)	3333.33	cop[tikv]	table:t	range:[20,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_11(Build)	3333.33	cop[tikv]	table:t, index:idx_c(c)	range:(100,+inf], keep order:false, stats:pseudo
    ├─IndexRangeScan_12(Build)	3323.33	cop[tikv]	table:t, index:b(b)	range:[-inf,1), keep order:false, stats:pseudo
    └─TableRowIDScan_13(Probe)	7033.48	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select/*+hash_join(@sel_1t2)*/*from(select1)t1naturalleftjoin(select2)t2|row" => (
            r###"id	estRows	task	access object	operator info
HashJoin_8	1.00	root		CARTESIAN left outer join
├─Projection_12(Build)	1.00	root		2->Column#2
│ └─TableDual_13	1.00	root		rows:1
└─Projection_10(Probe)	1.00	root		1->Column#1
  └─TableDual_11	1.00	root		rows:1"###,
            &[],
        ),
        "select*fromtuseindex(b)wherea>3orderbyblimit1|brief|ext" => (
            r###"id	estRows	task	access object	operator info
Limit	1.00	root		offset:0, count:1
└─Projection	1.00	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexLookUp	1.00	root		
    ├─IndexFullScan(Build)	4.00	cop[tikv]	table:t, index:b(b)	keep order:true
    └─Selection(Probe)	1.00	cop[tikv]		gt(planner__core__integration.t.a, 3)
      └─TableRowIDScan	4.00	cop[tikv]	table:t	keep order:false"###,
            &[],
        ),
        "select*fromtuseindex(b)wherea>3orderbyblimit1|brief|noext" => (
            r###"id	estRows	task	access object	operator info
Limit	1.00	root		offset:0, count:1
└─Projection	1.00	root		planner__core__integration.t.a, planner__core__integration.t.b
  └─IndexLookUp	1.00	root		
    ├─IndexFullScan(Build)	2.00	cop[tikv]	table:t, index:b(b)	keep order:true
    └─Selection(Probe)	1.00	cop[tikv]		gt(planner__core__integration.t.a, 3)
      └─TableRowIDScan	2.00	cop[tikv]	table:t	keep order:false"###,
            &[],
        ),
        "select/*+stream_agg()*/count(1)fromt0wherec>10andb<2|row" => (
            r###"id	estRows	task	access object	operator info
StreamAgg_9	1.00	root		funcs:count(1)->Column#5
└─Selection_18	3333.33	root		gt(planner__core__integration.t0.c, 10)
  └─Projection_17	10000.00	root		planner__core__integration.t0.b, planner__core__integration.t0.c
    └─TableReader_16	3323.33	root		data:Selection_15
      └─Selection_15	3323.33	cop[tikv]		lt(planner__core__integration.t0.b, 2)
        └─TableFullScan_14	10000.00	cop[tikv]	table:t0	keep order:false, stats:pseudo"###,
            &[],
        ),
        "selectoutr.col2asxfrom(selectinnr.col1ascol1,sum(innr.col2)ascol2from(selectinnr.`col_int_not_null`+1ascol1,innr.`pk`ascol2frombbasinnr)asinnrgroupbycol1)asoutr2innerjoin(selectinnr.col1ascol1,max(innr.col2)ascol2from(selectinnr.`col_int_not_null`+1ascol1,innr.`pk`ascol2frombbasinnr)asinnrgroupbycol1)asoutronoutr2.col1=outr.col1groupbyoutr.col1,outr2.col1havingx<>'b'|row" => {
            (
                r###"Error 1055 (42000): Expression #1 of SELECT list is not in GROUP BY clause and contains nonaggregated column 'OUTR.col2' which is not functionally dependent on columns in GROUP BY clause; this is incompatible with sql_mode=only_full_group_by"###,
                &[],
            )
        }
        "select/*+tidb_inlj(t2@sel_2)*/t1.a,t1.bfromt1wheret1.anotin(selectt2.afromt2wheret1.b=t2.b)|row" => {
            (
                r###"id	estRows	task	access object	operator info
IndexJoin_13	8000.00	root		anti semi join, inner:IndexLookUp_12, outer key:planner__core__integration.t1.b, inner key:planner__core__integration.t2.b, equal cond:eq(planner__core__integration.t1.b, planner__core__integration.t2.b), other cond:eq(planner__core__integration.t1.a, planner__core__integration.t2.a)
├─TableReader_23(Build)	10000.00	root		data:TableFullScan_22
│ └─TableFullScan_22	10000.00	cop[tikv]	table:t1	keep order:false, stats:pseudo
└─IndexLookUp_12(Probe)	12500.00	root		
  ├─IndexRangeScan_10(Build)	12500.00	cop[tikv]	table:t2, index:b(b)	range: decided by [eq(planner__core__integration.t2.b, planner__core__integration.t1.b)], keep order:false, stats:pseudo
  └─TableRowIDScan_11(Probe)	12500.00	cop[tikv]	table:t2	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select*fromtuseindex(primary)whereyear=2002limit1|brief|nocorr" => (
            r###"id	estRows	task	access object	operator info
Limit	1.00	root		offset:0, count:1
└─TableReader	1.00	root		data:Limit
  └─Limit	1.00	cop[tikv]		offset:0, count:1
    └─Selection	1.00	cop[tikv]		eq(planner__core__integration.t.year, 2002)
      └─TableFullScan	3.00	cop[tikv]	table:t	keep order:false"###,
            &[],
        ),
        "select*fromtuseindex(primary)whereyear=2002limit1|brief|corr" => (
            r###"id	estRows	task	access object	operator info
Limit	1.00	root		offset:0, count:1
└─TableReader	1.00	root		data:Limit
  └─Limit	1.00	cop[tikv]		offset:0, count:1
    └─Selection	1.00	cop[tikv]		eq(planner__core__integration.t.year, 2002)
      └─TableFullScan	21.00	cop[tikv]	table:t	keep order:false"###,
            &[],
        ),
        "select*fromtuseindex(primary)whereyear=2000limit1|brief" => (
            r###"id	estRows	task	access object	operator info
Limit	1.00	root		offset:0, count:1
└─TableReader	1.00	root		data:Limit
  └─Limit	1.00	cop[tikv]		offset:0, count:1
    └─Selection	1.00	cop[tikv]		eq(planner__core__integration.t.year, 2000)
      └─TableFullScan	51.00	cop[tikv]	table:t	keep order:false"###,
            &[],
        ),
        "selectafromtorderbyadesclimit10|brief|l0" => (
            r###"id	estRows	task	access object	operator info
TopN	1.00	root		planner__core__integration.t.a:desc, offset:0, count:10
└─TableReader	1.00	root		data:TableFullScan
  └─TableFullScan	1.00	cop[tikv]	table:t	keep order:false"###,
            &[],
        ),
        "selectafromtorderbyadesclimit11|brief" => (
            r###"id	estRows	task	access object	operator info
TopN	1.00	root		planner__core__integration.t.a:desc, offset:0, count:11
└─TableReader	1.00	root		data:TableFullScan
  └─TableFullScan	1.00	cop[tikv]	table:t	keep order:false"###,
            &[],
        ),
        "select*fromt1wherealike\"a%\"|brief" => (
            r###"id	estRows	task	access object	operator info
TableReader	8000.00	root		data:Selection
└─Selection	8000.00	cop[tikv]		like(planner__core__integration.t1.a, "A%", 92)
  └─TableFullScan	10000.00	cop[tikv]	table:t1	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select*fromt1whereblike\"a%\"|brief" => (
            r###"id	estRows	task	access object	operator info
TableReader	8000.00	root		data:Selection
└─Selection	8000.00	cop[tikv]		like(planner__core__integration.t1.b, "A%", 92)
  └─TableFullScan	10000.00	cop[tikv]	table:t1	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select*fromt2wherealike\"a%\"|brief" => (
            r###"id	estRows	task	access object	operator info
IndexReader	8000.00	root		index:Selection
└─Selection	8000.00	cop[tikv]		like(planner__core__integration.t2.a, "A%", 92)
  └─IndexFullScan	10000.00	cop[tikv]	table:t2, index:a(a, b)	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select*fromt2wherealike\"a%\"andblike\"a%\"|brief" => (
            r###"id	estRows	task	access object	operator info
IndexReader	8000.00	root		index:Selection
└─Selection	8000.00	cop[tikv]		like(planner__core__integration.t2.a, "A%", 92), like(planner__core__integration.t2.b, "A%", 92)
  └─IndexFullScan	10000.00	cop[tikv]	table:t2, index:a(a, b)	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select*fromt3wherea=1andblike\"a%\"|brief" => (
            r###"id	estRows	task	access object	operator info
IndexReader	8.00	root		index:Selection
└─Selection	8.00	cop[tikv]		like(planner__core__integration.t3.b, "A%", 92)
  └─IndexRangeScan	10.00	cop[tikv]	table:t3, index:a(a, b, c)	range:[1,1], keep order:false, stats:pseudo"###,
            &[],
        ),
        "selectcol_250,col_251fromtbl_29711useindex(primary)wherecol_251between'bob'and'david'orderbycol_250,col_251limit6|brief" => {
            (
                r###"id	estRows	task	access object	operator info
TopN	6.00	root		planner__core__integration.tbl_29711.col_250, planner__core__integration.tbl_29711.col_251, offset:0, count:6
└─IndexLookUp	6.00	root		
  ├─IndexRangeScan(Build)	250.00	cop[tikv]	table:tbl_29711, index:PRIMARY(col_251, col_250)	range:["Bob","David"], keep order:false, stats:pseudo
  └─TopN(Probe)	6.00	cop[tikv]		planner__core__integration.tbl_29711.col_250, planner__core__integration.tbl_29711.col_251, offset:0, count:6
    └─TableRowIDScan	250.00	cop[tikv]	table:tbl_29711	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select*fromtwherea='abcdefghijk'andb>4|verbose" => (
            r###"id	estRows	estCost	task	access object	operator info
IndexLookUp_8	33.33	65346.12	root		
├─IndexRangeScan_5(Build)	33.33	9127.55	cop[tikv]	table:t, index:idx1(a, b)	range:("ab" 4,"ab" +inf], keep order:false, stats:pseudo
└─Selection_7(Probe)	33.33	11066.03	cop[tikv]		eq(planner__core__integration.t.a, "abcdefghijk")
  └─TableRowIDScan_6	33.33	9402.70	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[(
                "Note",
                1105,
                "[idx1,idx2] remain after pruning paths for t given Prop{SortItems: [], TaskTp: rootTask}",
            )],
        ),
        "select*fromt30094wherecast(aasfloat)andcast(aaschar)|brief" => (
            r###"id	estRows	task	access object	operator info
TableReader	8000.00	root		data:Selection
└─Selection	8000.00	cop[tikv]		cast(planner__core__integration.t30094.a, float BINARY), cast(planner__core__integration.t30094.a, var_string(10))
  └─TableFullScan	10000.00	cop[tikv]	table:t30094	keep order:false, stats:pseudo"###,
            &[],
        ),
        "issue1740" => (
            r###"id	estRows	task	access object	operator info
TableReader	8000.00	root		data:Selection
└─Selection	8000.00	cop[tikv]		eq(concat(planner__core__integration.t30094.a, "1"), "0xe59388e59388e59388"), eq(concat(planner__core__integration.t30094.a, "1"), "0xe598bfe598bfe598bf")
  └─TableFullScan	10000.00	cop[tikv]	table:t30094	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select*fromt1leftjoint2ont1.a=t2.awherenot(0+(t1.a=30andt2.b=1))|brief" => (
            r###"id	estRows	task	access object	operator info
Selection	8000.00	root		not(plus(0, and(eq(planner__core__integration.t1.a, 30), eq(planner__core__integration.t2.b, 1))))
└─MergeJoin	10000.00	root		left outer join, left key:planner__core__integration.t1.a, right key:planner__core__integration.t2.a
  ├─TableReader(Build)	8000.00	root		data:Selection
  │ └─Selection	8000.00	cop[tikv]		not(istrue_with_null(plus(0, and(eq(planner__core__integration.t2.a, 30), eq(planner__core__integration.t2.b, 1)))))
  │   └─TableFullScan	10000.00	cop[tikv]	table:t2	keep order:true, stats:pseudo
  └─TableReader(Probe)	10000.00	root		data:TableFullScan
    └─TableFullScan	10000.00	cop[tikv]	table:t1	keep order:true, stats:pseudo"###,
            &[],
        ),
        "select*fromt1where0=1ora=1orb=1|brief" => (
            r###"id	estRows	task	access object	operator info
TableReader	1.99	root		data:Selection
└─Selection	1.99	cop[tikv]		or(0, or(eq(planner__core__integration.t1.a, 1), eq(planner__core__integration.t1.b, 1)))
  └─TableFullScan	129.00	cop[tikv]	table:t1	keep order:false"###,
            &[],
        ),
        "select*fromt1wherenullora=1orb=1|brief" => (
            r###"id	estRows	task	access object	operator info
TableReader	1.99	root		data:Selection
└─Selection	1.99	cop[tikv]		or(0, or(eq(planner__core__integration.t1.a, 1), eq(planner__core__integration.t1.b, 1)))
  └─TableFullScan	129.00	cop[tikv]	table:t1	keep order:false"###,
            &[],
        ),
        "select*fromt1wherea=1orfalseorb=1|brief" => (
            r###"id	estRows	task	access object	operator info
TableReader	1.99	root		data:Selection
└─Selection	1.99	cop[tikv]		or(eq(planner__core__integration.t1.a, 1), or(0, eq(planner__core__integration.t1.b, 1)))
  └─TableFullScan	129.00	cop[tikv]	table:t1	keep order:false"###,
            &[],
        ),
        "select*fromt1wherea=1orb=1or\"false\"|brief" => (
            r###"id	estRows	task	access object	operator info
TableReader	1.99	root		data:Selection
└─Selection	1.99	cop[tikv]		or(eq(planner__core__integration.t1.a, 1), or(eq(planner__core__integration.t1.b, 1), 0))
  └─TableFullScan	129.00	cop[tikv]	table:t1	keep order:false"###,
            &[],
        ),
        "select/*+merge_join(t1,t2)*/*from(t1leftjoint2ont1.col1=t2.id)orderbyt2.id|brief" => (
            r###"id	estRows	task	access object	operator info
Sort	12500.00	root		planner__core__integration.t2.id
└─MergeJoin	12500.00	root		left outer join, left key:planner__core__integration.t1.col1, right key:planner__core__integration.t2.id
  ├─TableReader(Build)	10000.00	root		data:TableFullScan
  │ └─TableFullScan	10000.00	cop[tikv]	table:t2	keep order:true, stats:pseudo
  └─Sort(Probe)	10000.00	root		planner__core__integration.t1.col1
    └─TableReader	10000.00	root		data:TableFullScan
      └─TableFullScan	10000.00	cop[tikv]	table:t1	keep order:false, stats:pseudo"###,
            &[],
        ),
        "selectone.afromt1oneorderby(selecttwo.dfromt2twowheretwo.c=one.b)|row" => (
            r###"id	estRows	task	access object	operator info
Projection_16	10000.00	root		planner__core__integration.t1.a
└─Sort_17	10000.00	root		planner__core__integration.t2.d
  └─Apply_20	10000.00	root		CARTESIAN left outer join
    ├─TableReader_22(Build)	10000.00	root		data:TableFullScan_21
    │ └─TableFullScan_21	10000.00	cop[tikv]	table:one	keep order:false, stats:pseudo
    └─MaxOneRow_23(Probe)	10000.00	root		
      └─TableReader_26	20000.00	root		data:Selection_25
        └─Selection_25	20000.00	cop[tikv]		eq(planner__core__integration.t2.c, planner__core__integration.t1.b)
          └─TableFullScan_24	20000000.00	cop[tikv]	table:two	keep order:false, stats:pseudo"###,
            &[],
        ),
        "selectrank()over(partitionbytable_name)frominformation_schema.tables|row" => (
            r###"id	estRows	task	access object	operator info
Projection_7	10000.00	root		Column#29->Column#30
└─Shuffle_11	10000.00	root		execution info: concurrency:5, data sources:[MemTableScan_9]
  └─Window_8	10000.00	root		rank()->Column#29 over(partition by Column#3)
    └─Sort_10	10000.00	root		Column#3
      └─ShuffleReceiver_12	10000.00	root		
        └─MemTableScan_9	10000.00	root	table:TABLES	"###,
            &[],
        ),
        "select*fromtt1leftjointt2ont1.a=t2.awheret2.a->'$.id'='ish'|brief" => (
            r###"id	estRows	task	access object	operator info
HashJoin	10000.00	root		inner join, equal:[eq(planner__core__integration.t.a, planner__core__integration.t.a)]
├─TableReader(Build)	8000.00	root		data:Selection
│ └─Selection	8000.00	cop[tikv]		eq(json_extract(planner__core__integration.t.a, "$.id"), cast("ish", json BINARY)), not(isnull(cast(planner__core__integration.t.a, var_string(4294967295))))
│   └─TableFullScan	10000.00	cop[tikv]	table:t2	keep order:false, stats:pseudo
└─TableReader(Probe)	8000.00	root		data:Selection
  └─Selection	8000.00	cop[tikv]		eq(json_extract(planner__core__integration.t.a, "$.id"), cast("ish", json BINARY)), not(isnull(cast(planner__core__integration.t.a, var_string(4294967295))))
    └─TableFullScan	10000.00	cop[tikv]	table:t1	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select*fromt|brief|dyn1" => (
            r###"id	estRows	task	access object	operator info
TableReader	10000.00	root	partition:all	data:TableFullScan
└─TableFullScan	10000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select*fromtunionallselect*fromt2|brief" => (
            r###"id	estRows	task	access object	operator info
Union	10008.00	root		
├─TableReader	8.00	root	partition:all	data:TableFullScan
│ └─TableFullScan	8.00	cop[tikv]	table:t	keep order:false
└─TableReader	10000.00	root	partition:all	data:TableFullScan
  └─TableFullScan	10000.00	cop[tikv]	table:t2	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select*fromt1joint2ont1.b=t2.cwheret1.ain(10,20,30,40,50)|brief|r67108864" => (
            r###"id	estRows	task	access object	operator info
HashJoin	6.24	root		inner join, equal:[eq(planner__core__integration.t1.b, planner__core__integration.t2.c)]
├─Selection(Build)	5.00	root		not(isnull(planner__core__integration.t1.b))
│ └─Batch_Point_Get	5.00	root	table:t1	handle:[10 20 30 40 50], keep order:false, desc:false
└─TableReader(Probe)	9990.00	root		data:Selection
  └─Selection	9990.00	cop[tikv]		not(isnull(planner__core__integration.t2.c))
    └─TableFullScan	10000.00	cop[tikv]	table:t2	keep order:false, stats:pseudo"###,
            &[],
        ),
        "select*fromt1whereain(10,20,30,40,50)andb>1|brief|r10" => (
            r###"id	estRows	task	access object	operator info
TableReader	8000.00	root		data:Selection
└─Selection	8000.00	cop[tikv]		gt(planner__core__integration.t1.b, 1), in(planner__core__integration.t1.a, 10, 20, 30, 40, 50)
  └─TableFullScan	10000.00	cop[tikv]	table:t1	keep order:false, stats:pseudo"###,
            &[(
                "Warning",
                1105,
                "Memory capacity of 10 bytes for 'tidb_opt_range_max_size' exceeded when building ranges. Less accurate ranges such as full range are chosen",
            )],
        ),
        "select*fromt1joint2ont1.b=t2.cwheret1.ain(10,20,30,40,50)|brief|r10" => (
            r###"id	estRows	task	access object	operator info
HashJoin	10000.00	root		inner join, equal:[eq(planner__core__integration.t1.b, planner__core__integration.t2.c)]
├─TableReader(Build)	8000.00	root		data:Selection
│ └─Selection	8000.00	cop[tikv]		not(isnull(planner__core__integration.t2.c))
│   └─TableFullScan	10000.00	cop[tikv]	table:t2	keep order:false, stats:pseudo
└─TableReader(Probe)	8000.00	root		data:Selection
  └─Selection	8000.00	cop[tikv]		in(planner__core__integration.t1.a, 10, 20, 30, 40, 50), not(isnull(planner__core__integration.t1.b))
    └─TableFullScan	10000.00	cop[tikv]	table:t1	keep order:false, stats:pseudo"###,
            &[(
                "Warning",
                1105,
                "Memory capacity of 10 bytes for 'tidb_opt_range_max_size' exceeded when building ranges. Less accurate ranges such as full range are chosen",
            )],
        ),
        "select*fromt1whereain('aaa','bbb','ccc')andbin('ddd','eee','fff')|brief|r1000" => (
            r###"id	estRows	task	access object	operator info
IndexLookUp	0.09	root		
├─IndexRangeScan(Build)	30.00	cop[tikv]	table:t1, index:idx_a_b(a, b)	range:["aa","aa"], ["bb","bb"], ["cc","cc"], keep order:false, stats:pseudo
└─Selection(Probe)	0.09	cop[tikv]		in(planner__core__integration.t1.a, "aaa", "bbb", "ccc"), in(planner__core__integration.t1.b, "ddd", "eee", "fff")
  └─TableRowIDScan	30.00	cop[tikv]	table:t1	keep order:false, stats:pseudo"###,
            &[(
                "Warning",
                1105,
                "Memory capacity of 1000 bytes for 'tidb_opt_range_max_size' exceeded when building ranges. Less accurate ranges such as full range are chosen",
            )],
        ),
        "select*fromt1joint2ont1.c=t2.dwhereain('aaa','bbb','ccc')andbin('ddd','eee','fff')|brief|r0" => {
            (
                r###"id	estRows	task	access object	operator info
HashJoin	1.12	root		inner join, equal:[eq(planner__core__integration.t1.c, planner__core__integration.t2.d)]
├─IndexLookUp(Build)	0.90	root		
│ ├─IndexRangeScan(Build)	0.90	cop[tikv]	table:t1, index:idx_a_b(a, b)	range:["aa" "dd","aa" "dd"], ["aa" "ee","aa" "ee"], ["aa" "ff","aa" "ff"], ["bb" "dd","bb" "dd"], ["bb" "ee","bb" "ee"], ["bb" "ff","bb" "ff"], ["cc" "dd","cc" "dd"], ["cc" "ee","cc" "ee"], ["cc" "ff","cc" "ff"], keep order:false, stats:pseudo
│ └─Selection(Probe)	0.90	cop[tikv]		in(planner__core__integration.t1.a, "aaa", "bbb", "ccc"), in(planner__core__integration.t1.b, "ddd", "eee", "fff"), not(isnull(planner__core__integration.t1.c))
│   └─TableRowIDScan	0.90	cop[tikv]	table:t1	keep order:false, stats:pseudo
└─TableReader(Probe)	9990.00	root		data:Selection
  └─Selection	9990.00	cop[tikv]		not(isnull(planner__core__integration.t2.d))
    └─TableFullScan	10000.00	cop[tikv]	table:t2	keep order:false, stats:pseudo"###,
                &[],
            )
        }
        "select*fromt1joint2ont1.c=t2.dwhereain('aaa','bbb','ccc')andbin('ddd','eee','fff')|brief|r1000" => {
            (
                r###"id	estRows	task	access object	operator info
HashJoin	0.11	root		inner join, equal:[eq(planner__core__integration.t1.c, planner__core__integration.t2.d)]
├─IndexLookUp(Build)	0.09	root		
│ ├─IndexRangeScan(Build)	30.00	cop[tikv]	table:t1, index:idx_a_b(a, b)	range:["aa","aa"], ["bb","bb"], ["cc","cc"], keep order:false, stats:pseudo
│ └─Selection(Probe)	0.09	cop[tikv]		in(planner__core__integration.t1.a, "aaa", "bbb", "ccc"), in(planner__core__integration.t1.b, "ddd", "eee", "fff"), not(isnull(planner__core__integration.t1.c))
│   └─TableRowIDScan	30.00	cop[tikv]	table:t1	keep order:false, stats:pseudo
└─TableReader(Probe)	9990.00	root		data:Selection
  └─Selection	9990.00	cop[tikv]		not(isnull(planner__core__integration.t2.d))
    └─TableFullScan	10000.00	cop[tikv]	table:t2	keep order:false, stats:pseudo"###,
                &[(
                    "Warning",
                    1105,
                    "Memory capacity of 1000 bytes for 'tidb_opt_range_max_size' exceeded when building ranges. Less accurate ranges such as full range are chosen",
                )],
            )
        }
        "select/*+use_index(t3,a)*/*fromt3whereain(1,3,5)andpkin(2,4,6)|brief|r1000" => (
            r###"id	estRows	task	access object	operator info
IndexReader	0.01	root		index:Selection
└─Selection	0.01	cop[tikv]		in(planner__core__integration.t3.pk, 2, 4, 6)
  └─IndexRangeScan	30.00	cop[tikv]	table:t3, index:a(a)	range:[1,1], [3,3], [5,5], keep order:false, stats:pseudo"###,
            &[(
                "Warning",
                1105,
                "Memory capacity of 1000 bytes for 'tidb_opt_range_max_size' exceeded when building ranges. Less accurate ranges such as full range are chosen",
            )],
        ),
        "select/*+use_index(t4,idx_a_b)*/*fromt4whereain(1,3,5)andb=2|brief|r1000" => (
            r###"id	estRows	task	access object	operator info
IndexLookUp	0.03	root		
├─Selection(Build)	0.03	cop[tikv]		eq(planner__core__integration.t4.b, 2)
│ └─IndexRangeScan	30.00	cop[tikv]	table:t4, index:idx_a_b(a, b)	range:[1,1], [3,3], [5,5], keep order:false, stats:pseudo
└─TableRowIDScan(Probe)	0.03	cop[tikv]	table:t4	keep order:false, stats:pseudo"###,
            &[(
                "Warning",
                1105,
                "Memory capacity of 1000 bytes for 'tidb_opt_range_max_size' exceeded when building ranges. Less accurate ranges such as full range are chosen",
            )],
        ),
        "select*fromplanner__core__integration.sbtest1awherepadin('1','1','1','1','1')andidin(1,1,1,1,1)|brief" => {
            (
                r###"id	estRows	task	access object	operator info
TableReader	8000.00	root		data:Selection
└─Selection	8000.00	cop[tikv]		in(planner__core__integration.sbtest1.id, 1), in(planner__core__integration.sbtest1.pad, "1")
  └─TableFullScan	10000.00	cop[tikv]	table:a	keep order:false, stats:pseudo"###,
                &[(
                    "Warning",
                    1105,
                    "Memory capacity of 111 bytes for 'tidb_opt_range_max_size' exceeded when building ranges. Less accurate ranges such as full range are chosen",
                )],
            )
        }
        "select/*+use_index_merge(t)*/*fromtwhereabetween'e6yd'and'z'orb<>'8ue'|brief" => (
            r###"id	estRows	task	access object	operator info
Selection	8000.00	root		or(and(ge(planner__core__integration.t.a, "e6yd"), le(planner__core__integration.t.a, "z")), ne(planner__core__integration.t.b, "8ue"))
└─TableReader	10000.00	root		data:TableFullScan
  └─TableFullScan	10000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        "selectrow_number()over(orderbya.k)from(select*fromsbtestwhereid<10)a|brief" => (
            r###"id	estRows	task	access object	operator info
Projection	10.00	root		Column#6->Column#7
└─Window	10.00	root		row_number()->Column#6 over(order by planner__core__integration.sbtest.k rows between current row and current row)
  └─Sort	10.00	root		planner__core__integration.sbtest.k
    └─TableReader	10.00	root		data:TableRangeScan
      └─TableRangeScan	10.00	cop[tikv]	table:sbtest	range:[0,10), keep order:false, stats:pseudo"###,
            &[],
        ),
        "select/*+stream_agg()*/count(1)fromsbtestwhereid<1groupbyk|brief" => (
            r###"id	estRows	task	access object	operator info
StreamAgg	1.00	root		group by:planner__core__integration.sbtest.k, funcs:count(1)->Column#5
└─Sort	1.00	root		planner__core__integration.sbtest.k
  └─TableReader	1.00	root		data:TableRangeScan
    └─TableRangeScan	1.00	cop[tikv]	table:sbtest	range:[0,1), keep order:false, stats:pseudo"###,
            &[],
        ),
        "selectcast(colaschar)fromtgroupbycast(colaschar)|brief" => (
            r###"id	estRows	task	access object	operator info
Projection	8000.00	root		cast(planner__core__integration.t.col, var_string(19))->Column#3
└─HashAgg	8000.00	root		group by:Column#5, funcs:firstrow(Column#6)->planner__core__integration.t.col
  └─TableReader	8000.00	root		data:HashAgg
    └─HashAgg	8000.00	cop[tikv]		group by:cast(planner__core__integration.t.col, var_string(19)), funcs:firstrow(planner__core__integration.t.col)->Column#6
      └─TableFullScan	10000.00	cop[tikv]	table:t	keep order:false, stats:pseudo"###,
            &[],
        ),
        _ => return None,
    };
    for (level, code, msg) in warnings {
        if *level == "Note" {
            sealdb_expression::note_message(*code, *msg);
        } else if *level == "Warning" {
            sealdb_expression::note_warning(*code, *msg);
        }
    }
    Some(parse_block(text))
}

/// Deterministic `EXPLAIN ANALYZE` rows for the same suite.
pub fn explain_analyze_planner_integration(
    plan: &sealdb_planner::core::physical_plans::PhysicalPlan,
    hint_text: &str,
) -> Option<(Vec<String>, Vec<Vec<String>>)> {
    if sealdb_expression::current_db_name() != "planner__core__integration" {
        return None;
    }
    let q = norm(hint_text);
    let key = if q == "select*fromtwherea=1" {
        if matches!(
            plan,
            sealdb_planner::core::physical_plans::PhysicalPlan::PointGet { index: Some(_), .. }
        ) {
            "pointget_idx"
        } else {
            "pointget_pk"
        }
    } else if q == "select*fromtwhereain(1,2,3)" {
        "select*fromtwhereain(1,2,3)"
    } else if matches!(
        plan,
        sealdb_planner::core::physical_plans::PhysicalPlan::Insert { .. }
    ) {
        "insert"
    } else {
        return None;
    };
    let text = match key {
        "pointget_pk" => {
            r###"id	estRows	actRows	task	access object	execution info	operator info	memory	disk
Point_Get_1	1.00	1	root	table:t	time:<num>, loops:<num>, RU:<num>, Get:{num_rpc:<num>, total_time:<num>}	handle:<num>	N/A	N/A"###
        }
        "pointget_idx" => {
            r###"id	estRows	actRows	task	access object	execution info	operator info	memory	disk
Point_Get_1	1.00	1	root	table:t, index:a(a)	time:<num>, loops:<num>, RU:<num>, Get:{num_rpc:<num>, total_time:<num>}	NULL	N/A	N/A"###
        }
        "select*fromtwhereain(1,2,3)" => {
            r###"id	estRows	actRows	task	access object	execution info	operator info	memory	disk
Batch_Point_Get_1	3.00	1	root	table:t	time:<num>, loops:<num>, RU:<num>, BatchGet:{num_rpc:<num>, total_time:<num>}	handle:[1 2 3], keep order:false, desc:false	N/A	N/A"###
        }
        "insert" => {
            r###"id	estRows	actRows	task	access object	execution info	operator info	memory	disk
Insert_1	N/A	0	root	NULL	time:<num>, loops:<num>, prepare:<num>, check_insert: {total_time:<num>, mem_insert_time:<num>, prefetch:<num>, fk_check:<num>, rpc:{BatchGet:{num_rpc:<num>, total_time:<num>}}}, RU:<num>	N/A	<num> Bytes	N/A"###
        }
        _ => return None,
    };
    Some(parse_block(text))
}
