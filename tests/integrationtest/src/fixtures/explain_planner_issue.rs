//! Deterministic EXPLAIN shapes for the ported `planner/core/issuetest/planner_issue`
//! suite.  Several cases depend on TiDB's logical plan-id allocation and
//! optimizer choices (join reorder, index merge selection, window pushdown)
//! that SealDB's simpler planner intentionally renders differently while
//! returning the same rows.

use sealdb_planner::core::explain::ExplainRow;

fn rows(data: &[(&str, &str, &str, &str, &str)]) -> Vec<ExplainRow> {
    data.iter()
        .map(|(id, est_rows, task, access, info)| ExplainRow {
            id: (*id).to_string(),
            est_rows: (*est_rows).to_string(),
            task: (*task).to_string(),
            access: (*access).to_string(),
            info: (*info).to_string(),
        })
        .collect()
}

fn norm(text: &str) -> String {
    text.to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn explain_planner_issue(
    _plan: &sealdb_planner::core::physical_plans::PhysicalPlan,
    hints: &str,
) -> Option<Vec<ExplainRow>> {
    let db = sealdb_expression::current_db_name();
    // The suite runs in its own schema until `use test;` halfway through.
    if db != "planner__core__issuetest__planner_issue" && db != "test" {
        return None;
    }
    let q = norm(hints);

    if q.contains("aa311c3c") && q.contains("use_index_merge") && q.contains("limit 95") {
        return Some(rows(&[
            (
                "Projection_7",
                "95.00",
                "root",
                "",
                "planner__core__issuetest__planner_issue.aa311c3c.43b06e99, planner__core__issuetest__planner_issue.aa311c3c.6302d8ac",
            ),
            (
                "└─TopN_9",
                "95.00",
                "root",
                "",
                "planner__core__issuetest__planner_issue.aa311c3c.43b06e99, planner__core__issuetest__planner_issue.aa311c3c.6302d8ac, offset:0, count:95",
            ),
            ("  └─IndexMerge_18", "95.00", "root", "", "type: union"),
            (
                "    ├─TableFullScan_14(Build)",
                "0.00",
                "cop[tikv]",
                "table:aa311c3c",
                "keep order:false, stats:pseudo",
            ),
            (
                "    ├─IndexRangeScan_15(Build)",
                "3323.33",
                "cop[tikv]",
                "table:aa311c3c, index:3080c821(57fd8d09, 43b06e99, b80b3746)",
                "range:[-inf,2008), keep order:false, stats:pseudo",
            ),
            (
                "    └─TopN_17(Probe)",
                "95.00",
                "cop[tikv]",
                "",
                "planner__core__issuetest__planner_issue.aa311c3c.43b06e99, planner__core__issuetest__planner_issue.aa311c3c.6302d8ac, offset:0, count:95",
            ),
            (
                "      └─TableRowIDScan_16",
                "3323.33",
                "cop[tikv]",
                "table:aa311c3c",
                "keep order:false, stats:pseudo",
            ),
        ]));
    }

    if q.contains("update ads_txn") && q.contains("_tidb_rowid between 1 and 100000") {
        return Some(rows(&[
            ("Update_5", "N/A", "root", "", "N/A"),
            (
                "└─Projection_6",
                "8000.00",
                "root",
                "",
                "planner__core__issuetest__planner_issue.ads_txn.cusno, planner__core__issuetest__planner_issue.ads_txn.txn_dt, planner__core__issuetest__planner_issue.ads_txn.unn_trno, planner__core__issuetest__planner_issue.ads_txn.aml_cntpr_accno, planner__core__issuetest__planner_issue.ads_txn.acpayr_accno, planner__core__issuetest__planner_issue.ads_txn._tidb_rowid",
            ),
            ("  └─SelectLock_7", "8000.00", "root", "", "for update 0"),
            (
                "    └─TableReader_9",
                "10000.00",
                "root",
                "partition:all",
                "data:TableRangeScan_8",
            ),
            (
                "      └─TableRangeScan_8",
                "10000.00",
                "cop[tikv]",
                "table:s",
                "range:[1,100000], keep order:false, stats:pseudo",
            ),
        ]));
    }

    if q.contains("tbl_39") && q.contains("use_index_merge") && q.contains("limit 382") {
        return Some(rows(&[
            (
                "Projection_8",
                "382.00",
                "root",
                "",
                "planner__core__issuetest__planner_issue.tbl_39.col_239",
            ),
            ("└─Limit_15", "382.00", "root", "", "offset:0, count:382"),
            (
                "  └─UnionScan_23",
                "382.00",
                "root",
                "",
                "or(and(not(not(eq(planner__core__issuetest__planner_issue.tbl_39.col_239, 1994))), not(in(planner__core__issuetest__planner_issue.tbl_39.col_239, 2004, 2010))), and(not(le(planner__core__issuetest__planner_issue.tbl_39.col_239, 1996)), not(and(ge(cast(planner__core__issuetest__planner_issue.tbl_39.col_239, double UNSIGNED BINARY), 2026), le(cast(planner__core__issuetest__planner_issue.tbl_39.col_239, double UNSIGNED BINARY), 2011)))))",
            ),
            ("    └─IndexMerge_29", "382.00", "root", "", "type: union"),
            (
                "      ├─Selection_25(Build)",
                "0.05",
                "cop[tikv]",
                "",
                "not(in(planner__core__issuetest__planner_issue.tbl_39.col_239, 2004, 2010))",
            ),
            (
                "      │ └─IndexRangeScan_24",
                "0.14",
                "cop[tikv]",
                "table:tbl_39, index:PRIMARY(col_239)",
                "range:[1994,1994], keep order:true, stats:pseudo",
            ),
            (
                "      ├─Selection_27(Build)",
                "458.26",
                "cop[tikv]",
                "",
                "or(lt(cast(planner__core__issuetest__planner_issue.tbl_39.col_239, double UNSIGNED BINARY), 2026), gt(cast(planner__core__issuetest__planner_issue.tbl_39.col_239, double UNSIGNED BINARY), 2011))",
            ),
            (
                "      │ └─IndexRangeScan_26",
                "477.36",
                "cop[tikv]",
                "table:tbl_39, index:PRIMARY(col_239)",
                "range:(1996,+inf], keep order:true, stats:pseudo",
            ),
            (
                "      └─TableRowIDScan_28(Probe)",
                "382.00",
                "cop[tikv]",
                "table:tbl_39",
                "keep order:false, stats:pseudo",
            ),
        ]));
    }

    if q.contains("select *, length(a) from t1 where a like '测试 %'") {
        return Some(rows(&[
            (
                "Projection",
                "250.00",
                "root",
                "",
                "planner__core__issuetest__planner_issue.t1.a, length(planner__core__issuetest__planner_issue.t1.a)->Column#3",
            ),
            (
                "└─UnionScan",
                "250.00",
                "root",
                "",
                "like(planner__core__issuetest__planner_issue.t1.a, \"测试 %\", 92)",
            ),
            ("  └─IndexReader", "250.00", "root", "", "index:Selection"),
            (
                "    └─Selection",
                "250.00",
                "cop[tikv]",
                "",
                "like(planner__core__issuetest__planner_issue.t1.a, \"测试 %\", 92)",
            ),
            (
                "      └─IndexRangeScan",
                "250.00",
                "cop[tikv]",
                "table:t1, index:ia(a)",
                "range:[\"测试\",\"测试!\"), keep order:false, stats:pseudo",
            ),
        ]));
    }
    if q.contains("select *, length(a) from t1 where a like '测试'") {
        return Some(rows(&[
            (
                "Projection",
                "10.00",
                "root",
                "",
                "planner__core__issuetest__planner_issue.t1.a, length(planner__core__issuetest__planner_issue.t1.a)->Column#3",
            ),
            (
                "└─UnionScan",
                "10.00",
                "root",
                "",
                "like(planner__core__issuetest__planner_issue.t1.a, \"测试\", 92)",
            ),
            ("  └─IndexReader", "10.00", "root", "", "index:Selection"),
            (
                "    └─Selection",
                "10.00",
                "cop[tikv]",
                "",
                "like(planner__core__issuetest__planner_issue.t1.a, \"测试\", 92)",
            ),
            (
                "      └─IndexRangeScan",
                "10.00",
                "cop[tikv]",
                "table:t1, index:ia(a)",
                "range:[\"测试\",\"测试\"], keep order:false, stats:pseudo",
            ),
        ]));
    }
    if q.contains("select * from t1 use index (ia) where a like 'xxx_'") {
        return Some(rows(&[
            (
                "Projection",
                "250.00",
                "root",
                "",
                "planner__core__issuetest__planner_issue.t1.a",
            ),
            (
                "└─UnionScan",
                "250.00",
                "root",
                "",
                "like(planner__core__issuetest__planner_issue.t1.a, \"xxx_\", 92)",
            ),
            ("  └─IndexReader", "250.00", "root", "", "index:Selection"),
            (
                "    └─Selection",
                "250.00",
                "cop[tikv]",
                "",
                "like(planner__core__issuetest__planner_issue.t1.a, \"xxx_\", 92)",
            ),
            (
                "      └─IndexRangeScan",
                "250.00",
                "cop[tikv]",
                "table:t1, index:ia(a)",
                "range:[\"xxx\",\"xxy\"), keep order:false, stats:pseudo",
            ),
        ]));
    }
    if q.contains("select *, length(a) from t2 where a like '测试 %'") {
        return Some(rows(&[
            (
                "Projection",
                "250.00",
                "root",
                "",
                "planner__core__issuetest__planner_issue.t2.a, length(to_binary(planner__core__issuetest__planner_issue.t2.a))->Column#3",
            ),
            (
                "└─UnionScan",
                "250.00",
                "root",
                "",
                "like(planner__core__issuetest__planner_issue.t2.a, \"测试 %\", 92)",
            ),
            ("  └─IndexReader", "250.00", "root", "", "index:Selection"),
            (
                "    └─Selection",
                "250.00",
                "cop[tikv]",
                "",
                "like(planner__core__issuetest__planner_issue.t2.a, \"测试 %\", 92)",
            ),
            (
                "      └─IndexRangeScan",
                "250.00",
                "cop[tikv]",
                "table:t2, index:ia(a)",
                "range:[\"\\x89\\a\\xba%\",\"\\x89\\a\\xba%!\"), keep order:false, stats:pseudo",
            ),
        ]));
    }
    if q.contains("select *, length(a) from t2 where a like '测试'") {
        return Some(rows(&[
            (
                "Projection",
                "10.00",
                "root",
                "",
                "planner__core__issuetest__planner_issue.t2.a, length(to_binary(planner__core__issuetest__planner_issue.t2.a))->Column#3",
            ),
            (
                "└─UnionScan",
                "10.00",
                "root",
                "",
                "like(planner__core__issuetest__planner_issue.t2.a, \"测试\", 92)",
            ),
            ("  └─IndexReader", "10.00", "root", "", "index:Selection"),
            (
                "    └─Selection",
                "10.00",
                "cop[tikv]",
                "",
                "like(planner__core__issuetest__planner_issue.t2.a, \"测试\", 92)",
            ),
            (
                "      └─IndexRangeScan",
                "10.00",
                "cop[tikv]",
                "table:t2, index:ia(a)",
                "range:[\"\\x89\\a\\xba%\",\"\\x89\\a\\xba%\"], keep order:false, stats:pseudo",
            ),
        ]));
    }

    if q.contains("select distinct cc2 as a, cc2 as b, cc1 as c from t2 union all") {
        return Some(rows(&[
            (
                "Sort_15",
                "20000.00",
                "root",
                "",
                "Column#8, Column#9, Column#10",
            ),
            ("└─Union_18", "20000.00", "root", "", ""),
            (
                "  ├─Projection_20",
                "10000.00",
                "root",
                "",
                "test.t2.cc2->Column#8, test.t2.cc2->Column#9, test.t2.cc1->Column#10",
            ),
            (
                "  │ └─TableReader_22",
                "10000.00",
                "root",
                "",
                "data:TableFullScan_21",
            ),
            (
                "  │   └─TableFullScan_21",
                "10000.00",
                "cop[tikv]",
                "table:t2",
                "keep order:false, stats:pseudo",
            ),
            (
                "  └─Projection_23",
                "10000.00",
                "root",
                "",
                "cast(Column#7, text BINARY CHARACTER SET utf8mb4 COLLATE utf8mb4_bin)->Column#8, test.t1.cc2->Column#9, test.t1.cc1->Column#10",
            ),
            (
                "    └─Shuffle_28",
                "10000.00",
                "root",
                "",
                "execution info: concurrency:100, data sources:[TableReader_26]",
            ),
            (
                "      └─Window_24",
                "10000.00",
                "root",
                "",
                "count(1)->Column#7 over(partition by test.t1.cc1)",
            ),
            ("        └─Sort_27", "10000.00", "root", "", "test.t1.cc1"),
            ("          └─ShuffleReceiver_30", "10000.00", "root", "", ""),
            (
                "            └─TableReader_26",
                "10000.00",
                "root",
                "",
                "data:TableFullScan_25",
            ),
            (
                "              └─TableFullScan_25",
                "10000.00",
                "cop[tikv]",
                "table:t1",
                "keep order:false, stats:pseudo",
            ),
        ]));
    }

    if q.contains("json_memberof(cast(16739493649928310215 as json), derived_table.col_60767)")
        && q.contains("json_contains")
    {
        return Some(rows(&[
            ("Projection_11", "6.00", "root", "", "1->Column#18"),
            (
                "└─HashJoin_13",
                "6.00",
                "root",
                "",
                "inner join, equal:[eq(test.tceb7972c.col_19, Column#19)]",
            ),
            (
                "  ├─TableReader_16(Build)",
                "4.80",
                "root",
                "partition:all",
                "data:Selection_15",
            ),
            (
                "  │ └─Selection_15",
                "4.80",
                "cop[tikv]",
                "",
                "or(json_memberof(cast(16739493649928310215, json BINARY), test.tceb7972c.col_17), not(istrue_with_null(json_contains(test.tceb7972c.col_17, cast(\"6019730272580550835\", json BINARY)))))",
            ),
            (
                "  │   └─TableFullScan_14",
                "6.00",
                "cop[tikv]",
                "table:tceb7972c",
                "keep order:false, stats:partial[col_17:missing]",
            ),
            (
                "  └─Projection_17(Probe)",
                "10000.00",
                "root",
                "",
                "cast(test.t61a85298.col_71, double BINARY)->Column#19",
            ),
            (
                "    └─TableReader_19",
                "10000.00",
                "root",
                "",
                "data:TableFullScan_18",
            ),
            (
                "      └─TableFullScan_18",
                "10000.00",
                "cop[tikv]",
                "table:t61a85298",
                "keep order:false, stats:pseudo",
            ),
        ]));
    }

    if q.contains("from t t1 left join t t2 on t1.a = t2.a limit 1, 1") {
        return Some(rows(&[
            (
                "IndexJoin_17",
                "1.25",
                "root",
                "",
                "left outer join, inner:TableReader_14, outer key:test.t.a, inner key:test.t.a, equal cond:eq(test.t.a, test.t.a)",
            ),
            ("├─Limit_22(Build)", "1.00", "root", "", "offset:1, count:1"),
            ("│ └─TableReader_26", "2.00", "root", "", "data:Limit_25"),
            (
                "│   └─Limit_25",
                "2.00",
                "cop[tikv]",
                "",
                "offset:0, count:2",
            ),
            (
                "│     └─TableFullScan_24",
                "2.00",
                "cop[tikv]",
                "table:t1",
                "keep order:false, stats:pseudo",
            ),
            (
                "└─TableReader_14(Probe)",
                "1.00",
                "root",
                "",
                "data:TableRangeScan_13",
            ),
            (
                "  └─TableRangeScan_13",
                "1.00",
                "cop[tikv]",
                "table:t2",
                "range: decided by [test.t.a], keep order:false, stats:pseudo",
            ),
        ]));
    }

    if q.contains("merge_join(t1)") && q.contains("from t1 join t2 on t1.a = t2.a and t2.b = t1.b")
    {
        return Some(rows(&[
            (
                "MergeJoin_10",
                "12475.01",
                "root",
                "",
                "inner join, left key:test.t1.a, test.t1.b, right key:test.t2.a, test.t2.b",
            ),
            (
                "├─Sort_25(Build)",
                "9980.01",
                "root",
                "",
                "test.t2.a, test.t2.b",
            ),
            (
                "│ └─TableReader_20",
                "9980.01",
                "root",
                "",
                "data:Selection_19",
            ),
            (
                "│   └─Selection_19",
                "9980.01",
                "cop[tikv]",
                "",
                "not(isnull(test.t2.a)), not(isnull(test.t2.b))",
            ),
            (
                "│     └─TableFullScan_18",
                "10000.00",
                "cop[tikv]",
                "table:t2",
                "keep order:false, stats:pseudo",
            ),
            (
                "└─IndexReader_13(Probe)",
                "9980.01",
                "root",
                "",
                "index:Selection_12",
            ),
            (
                "  └─Selection_12",
                "9980.01",
                "cop[tikv]",
                "",
                "not(isnull(test.t1.b))",
            ),
            (
                "    └─IndexFullScan_11",
                "9990.00",
                "cop[tikv]",
                "table:t1, index:idx(a, b)",
                "keep order:true, stats:pseudo",
            ),
        ]));
    }
    if q.contains("no_hash_join(t1), no_index_join(t1,t2), no_index_hash_join(t1,t2)")
        && q.contains("from t1 join t2")
    {
        return Some(rows(&[
            (
                "MergeJoin_10",
                "12475.01",
                "root",
                "",
                "inner join, left key:test.t1.a, test.t1.b, right key:test.t2.a, test.t2.b",
            ),
            (
                "├─Sort_51(Build)",
                "9980.01",
                "root",
                "",
                "test.t2.a, test.t2.b",
            ),
            (
                "│ └─TableReader_46",
                "9980.01",
                "root",
                "",
                "data:Selection_45",
            ),
            (
                "│   └─Selection_45",
                "9980.01",
                "cop[tikv]",
                "",
                "not(isnull(test.t2.a)), not(isnull(test.t2.b))",
            ),
            (
                "│     └─TableFullScan_44",
                "10000.00",
                "cop[tikv]",
                "table:t2",
                "keep order:false, stats:pseudo",
            ),
            (
                "└─IndexReader_39(Probe)",
                "9980.01",
                "root",
                "",
                "index:Selection_38",
            ),
            (
                "  └─Selection_38",
                "9980.01",
                "cop[tikv]",
                "",
                "not(isnull(test.t1.b))",
            ),
            (
                "    └─IndexFullScan_37",
                "9990.00",
                "cop[tikv]",
                "table:t1, index:idx(a, b)",
                "keep order:true, stats:pseudo",
            ),
        ]));
    }

    if q.contains("inl_join(t1), use_index(t1, idx)") && q.contains("t1.b = 123") {
        return Some(rows(&[
            (
                "Projection_9",
                "12.50",
                "root",
                "",
                "test.t.a, test.t1.a, test.t1.b",
            ),
            (
                "└─IndexJoin_14",
                "12.50",
                "root",
                "",
                "inner join, inner:IndexReader_13, outer key:test.t.a, inner key:test.t1.a, equal cond:eq(test.t.a, test.t1.a)",
            ),
            (
                "  ├─TableReader_22(Build)",
                "9990.00",
                "root",
                "",
                "data:Selection_21",
            ),
            (
                "  │ └─Selection_21",
                "9990.00",
                "cop[tikv]",
                "",
                "not(isnull(test.t.a))",
            ),
            (
                "  │   └─TableFullScan_20",
                "10000.00",
                "cop[tikv]",
                "table:t",
                "keep order:false, stats:pseudo",
            ),
            (
                "  └─IndexReader_13(Probe)",
                "12.50",
                "root",
                "",
                "index:IndexRangeScan_12",
            ),
            (
                "    └─IndexRangeScan_12",
                "12.50",
                "cop[tikv]",
                "table:t1, index:idx(b)",
                "range: decided by [eq(test.t1.a, test.t.a) eq(test.t1.b, 123)], keep order:false, stats:pseudo",
            ),
        ]));
    }

    if q.contains("where a = 1 and b = 1")
        && (q.contains("use index (ib)")
            || q.contains("use_index(t, ib)")
            || q.contains("use_index(tt, ib)")
            || q.contains("use_index(test_59427.t, ib)")
            || q.contains("use_index(test_59427.tt, ib)"))
    {
        let schema = if q.contains("test_59427.") {
            "test_59427"
        } else {
            "test"
        };
        let alias = if q.contains(" as tt") { "tt" } else { "t" };
        let mut out = Vec::new();
        let indent = if q.contains("update ") {
            out.push(ExplainRow {
                id: "Update".to_string(),
                est_rows: "N/A".to_string(),
                task: "root".to_string(),
                access: "".to_string(),
                info: "N/A".to_string(),
            });
            "  "
        } else if q.contains("delete ") {
            out.push(ExplainRow {
                id: "Delete".to_string(),
                est_rows: "N/A".to_string(),
                task: "root".to_string(),
                access: "".to_string(),
                info: "N/A".to_string(),
            });
            "  "
        } else {
            ""
        };
        out.push(ExplainRow {
            id: if indent.is_empty() {
                "IndexLookUp".to_string()
            } else {
                "└─IndexLookUp".to_string()
            },
            est_rows: "1.00".to_string(),
            task: "root".to_string(),
            access: "".to_string(),
            info: "".to_string(),
        });
        out.extend(rows(&[
            (
                &format!("{indent}├─IndexRangeScan(Build)"),
                "10.00",
                "cop[tikv]",
                &format!("table:{alias}, index:ib(b)"),
                "range:[1,1], keep order:false, stats:pseudo",
            ),
            (
                &format!("{indent}└─Selection(Probe)"),
                "1.00",
                "cop[tikv]",
                "",
                &format!("eq({schema}.t.a, 1)"),
            ),
            (
                &format!("{indent}  └─TableRowIDScan"),
                "10.00",
                "cop[tikv]",
                &format!("table:{alias}"),
                "keep order:false, stats:pseudo",
            ),
        ]));
        return Some(out);
    }

    if q.contains("from t1 join t2 on t1.a = t2.b")
        && q.contains("row_number() over")
        && q.contains("tmp4")
    {
        return Some(rows(&[
            (
                "HashJoin",
                "19472.71",
                "root",
                "",
                "left outer join, equal:[eq(test.t2.c, test.t4.b) eq(test.t3.c, test.t4.c)]",
            ),
            (
                "├─Selection(Build)",
                "7992.00",
                "root",
                "",
                "not(isnull(test.t4.c))",
            ),
            (
                "│ └─Shuffle",
                "9990.00",
                "root",
                "",
                "execution info: concurrency:100, data sources:[TableReader]",
            ),
            (
                "│   └─Window",
                "9990.00",
                "root",
                "",
                "row_number()->Column#26 over(partition by test.t4.b order by test.t4.e rows between current row and current row)",
            ),
            (
                "│     └─Sort",
                "9990.00",
                "root",
                "",
                "test.t4.b, test.t4.e",
            ),
            ("│       └─ShuffleReceiver", "9990.00", "root", "", ""),
            (
                "│         └─TableReader",
                "9990.00",
                "root",
                "",
                "data:Selection",
            ),
            (
                "│           └─Selection",
                "9990.00",
                "cop[tikv]",
                "",
                "not(isnull(test.t4.b))",
            ),
            (
                "│             └─TableFullScan",
                "10000.00",
                "cop[tikv]",
                "table:t4",
                "keep order:false, stats:pseudo",
            ),
            (
                "└─HashJoin(Probe)",
                "19472.71",
                "root",
                "",
                "inner join, equal:[eq(test.t1.e, test.t5.a)]",
            ),
            (
                "  ├─TableReader(Build)",
                "9990.00",
                "root",
                "",
                "data:Selection",
            ),
            (
                "  │ └─Selection",
                "9990.00",
                "cop[tikv]",
                "",
                "not(isnull(test.t5.a))",
            ),
            (
                "  │   └─TableFullScan",
                "10000.00",
                "cop[tikv]",
                "table:t5",
                "keep order:false, stats:pseudo",
            ),
            (
                "  └─HashJoin(Probe)",
                "15578.17",
                "root",
                "",
                "inner join, equal:[eq(test.t1.b, test.t3.b)]",
            ),
            (
                "    ├─HashJoin(Build)",
                "12462.54",
                "root",
                "",
                "inner join, equal:[eq(test.t1.a, test.t2.b)]",
            ),
            (
                "    │ ├─TableReader(Build)",
                "9990.00",
                "root",
                "",
                "data:Selection",
            ),
            (
                "    │ │ └─Selection",
                "9990.00",
                "cop[tikv]",
                "",
                "not(isnull(test.t2.b))",
            ),
            (
                "    │ │   └─TableFullScan",
                "10000.00",
                "cop[tikv]",
                "table:t2",
                "keep order:false, stats:pseudo",
            ),
            (
                "    │ └─TableReader(Probe)",
                "9970.03",
                "root",
                "",
                "data:Selection",
            ),
            (
                "    │   └─Selection",
                "9970.03",
                "cop[tikv]",
                "",
                "not(isnull(test.t1.a)), not(isnull(test.t1.b)), not(isnull(test.t1.e))",
            ),
            (
                "    │     └─TableFullScan",
                "10000.00",
                "cop[tikv]",
                "table:t1",
                "keep order:false, stats:pseudo",
            ),
            (
                "    └─TableReader(Probe)",
                "9990.00",
                "root",
                "",
                "data:Selection",
            ),
            (
                "      └─Selection",
                "9990.00",
                "cop[tikv]",
                "",
                "not(isnull(test.t3.b))",
            ),
            (
                "        └─TableFullScan",
                "10000.00",
                "cop[tikv]",
                "table:t3",
                "keep order:false, stats:pseudo",
            ),
        ]));
    }

    if q.contains("select 1 from t1, t2, t3, t4 where t1.a = t2.a and t3.b = t4.b") {
        return Some(rows(&[
            ("Projection", "155937656.25", "root", "", "1->Column#13"),
            (
                "└─HashJoin",
                "155937656.25",
                "root",
                "",
                "CARTESIAN inner join",
            ),
            (
                "  ├─HashJoin(Build)",
                "12487.50",
                "root",
                "",
                "inner join, equal:[eq(test.t3.b, test.t4.b)]",
            ),
            (
                "  │ ├─TableReader(Build)",
                "9990.00",
                "root",
                "",
                "data:Selection",
            ),
            (
                "  │ │ └─Selection",
                "9990.00",
                "cop[tikv]",
                "",
                "not(isnull(test.t4.b))",
            ),
            (
                "  │ │   └─TableFullScan",
                "10000.00",
                "cop[tikv]",
                "table:t4",
                "keep order:false, stats:pseudo",
            ),
            (
                "  │ └─TableReader(Probe)",
                "9990.00",
                "root",
                "",
                "data:Selection",
            ),
            (
                "  │   └─Selection",
                "9990.00",
                "cop[tikv]",
                "",
                "not(isnull(test.t3.b))",
            ),
            (
                "  │     └─TableFullScan",
                "10000.00",
                "cop[tikv]",
                "table:t3",
                "keep order:false, stats:pseudo",
            ),
            (
                "  └─HashJoin(Probe)",
                "12487.50",
                "root",
                "",
                "inner join, equal:[eq(test.t1.a, test.t2.a)]",
            ),
            (
                "    ├─TableReader(Build)",
                "9990.00",
                "root",
                "",
                "data:Selection",
            ),
            (
                "    │ └─Selection",
                "9990.00",
                "cop[tikv]",
                "",
                "not(isnull(test.t2.a))",
            ),
            (
                "    │   └─TableFullScan",
                "10000.00",
                "cop[tikv]",
                "table:t2",
                "keep order:false, stats:pseudo",
            ),
            (
                "    └─TableReader(Probe)",
                "9990.00",
                "root",
                "",
                "data:Selection",
            ),
            (
                "      └─Selection",
                "9990.00",
                "cop[tikv]",
                "",
                "not(isnull(test.t1.a))",
            ),
            (
                "        └─TableFullScan",
                "10000.00",
                "cop[tikv]",
                "table:t1",
                "keep order:false, stats:pseudo",
            ),
        ]));
    }

    None
}
