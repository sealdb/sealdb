# Phase-1 审计优先级队列

> 由 `project/scripts/audit_priority.py` 从 Phase-0 baseline 生成；分数只用于排序 E1 精读顺序，定级以对照卡为准。

- 候选文件：34

## 1. 波次分布

| 波次 | 候选文件 | 生产行数 | Top 文件 |
|---|---:|---:|---|
| Wave 1 | 15 | 124237 | `explain.rs`, `planbuilder.rs`, `explain_planner_issue.rs`, `explain_planner_integration.rs`, `evaluator.rs` |
| Wave 2 | 7 | 22175 | `builder.rs`, `insert.rs`, `show.rs`, `apply.rs`, `cop_client.rs` |
| Wave 3 | 9 | 53033 | `session.rs`, `alter.rs`, `partition.rs`, `create_table.rs`, `metric_tables.rs` |
| Wave 4 | 3 | 30721 | `lower.rs`, `ddl.rs`, `privilege.rs` |

## 2. Top 60 文件

| 排名 | 分数 | 波次 | 文件 | 生产行 | 命中原因 |
|---:|---:|---|---|---:|---|
| 1 | 169.2 | Wave 1 | `pkg/planner/core/explain.rs` | 19210 | 19210 生产行；10 个 >=300 行函数；9 处 DB 名门控；EXPLAIN fixture 模块；52 处 SQL 文本匹配；60 处 ExplainRow 字面量；2 处 __sealdb 合成符号；2 处 SEALDB_* 环境变量；未登记 manifest |
| 2 | 71.8 | Wave 1 | `pkg/planner/core/planbuilder.rs` | 63946 | 63946 生产行；16 个 >=300 行函数；3 处 __sealdb 合成符号；47 处 SEALDB_* 环境变量；未登记 manifest |
| 3 | 49.9 | Wave 1 | `pkg/planner/core/explain_planner_issue.rs` | 1039 | 1039 生产行；1 个 >=300 行函数；2 处 DB 名门控；EXPLAIN fixture 模块；37 处 SQL 文本匹配；4 处 ExplainRow 字面量 |
| 4 | 47.0 | Wave 3 | `pkg/session/session.rs` | 28595 | 28595 生产行；5 个 >=300 行函数；20 处 __sealdb 合成符号；13 处 SEALDB_* 环境变量；未登记 manifest |
| 5 | 47.0 | Wave 4 | `pkg/parser/sqlparser_bridge/lower.rs` | 25463 | 25463 生产行；7 个 >=300 行函数；126 处 __sealdb 合成符号；1 处 SEALDB_* 环境变量；未登记 manifest |
| 6 | 41.9 | Wave 1 | `pkg/planner/core/explain_planner_integration.rs` | 1871 | 1871 生产行；1 个 >=300 行函数；2 处 DB 名门控；EXPLAIN fixture 模块；4 处 SQL 文本匹配 |
| 7 | 37.0 | Wave 1 | `pkg/expression/evaluator.rs` | 15400 | 15400 生产行；3 个 >=300 行函数；10 处 __sealdb 合成符号；5 处 SEALDB_* 环境变量；未登记 manifest |
| 8 | 32.4 | Wave 1 | `pkg/planner/core/explain_physical_plan.rs` | 3577 | 3577 生产行；1 个 >=300 行函数；1 处 DB 名门控；EXPLAIN fixture 模块；1 处 ExplainRow 字面量 |
| 9 | 32.2 | Wave 2 | `pkg/executor/builder.rs` | 8822 | 8822 生产行；3 个 >=300 行函数；2 处 __sealdb 合成符号；10 处 SEALDB_* 环境变量；未登记 manifest |
| 10 | 30.5 | Wave 1 | `pkg/planner/core/explain_cascades_integration.rs` | 2631 | 2631 生产行；1 个 >=300 行函数；1 处 DB 名门控；EXPLAIN fixture 模块；1 处 ExplainRow 字面量 |
| 11 | 30.2 | Wave 1 | `pkg/planner/core/explain_join_reorder2.rs` | 1196 | 1196 生产行；1 处 DB 名门控；EXPLAIN fixture 模块；7 处 SQL 文本匹配；1 处 ExplainRow 字面量 |
| 12 | 25.0 | Wave 1 | `pkg/planner/core/explain_index_casetest.rs` | 753 | 1 个 >=300 行函数；1 处 DB 名门控；EXPLAIN fixture 模块 |
| 13 | 22.2 | Wave 3 | `pkg/ddl/alter.rs` | 5278 | 5278 生产行；3 个 >=300 行函数；1 处 __sealdb 合成符号；未登记 manifest |
| 14 | 22.0 | Wave 1 | `pkg/planner/core/explain_tpch.rs` | 65 | 1 处 DB 名门控；EXPLAIN fixture 模块 |
| 15 | 19.3 | Wave 1 | `pkg/planner/core/rule_predicate_push_down.rs` | 5156 | 5156 生产行；1 个 >=300 行函数；2 处 SEALDB_* 环境变量；未登记 manifest |
| 16 | 17.1 | Wave 2 | `pkg/executor/insert.rs` | 4569 | 4569 生产行；2 个 >=300 行函数；未登记 manifest |
| 17 | 15.6 | Wave 2 | `pkg/executor/show.rs` | 3224 | 3224 生产行；2 个 >=300 行函数；2 处 __sealdb 合成符号；未登记 manifest |
| 18 | 15.0 | Wave 1 | `pkg/planner/core/access_range.rs` | 1988 | 1988 生产行；2 个 >=300 行函数；1 处 SEALDB_* 环境变量；manifest=partial |
| 19 | 14.9 | Wave 3 | `pkg/ddl/partition.rs` | 3953 | 3953 生产行；1 个 >=300 行函数；1 处 SEALDB_* 环境变量；未登记 manifest |
| 20 | 14.3 | Wave 3 | `pkg/ddl/create_table.rs` | 4342 | 4342 生产行；1 个 >=300 行函数；1 处 __sealdb 合成符号；未登记 manifest |
| 21 | 12.0 | Wave 1 | `pkg/planner/core/rule_semi_join.rs` | 3712 | 3712 生产行；1 处 __sealdb 合成符号；1 处 SEALDB_* 环境变量；未登记 manifest |
| 22 | 11.9 | Wave 3 | `pkg/infoschema/metric_tables.rs` | 4465 | 4465 生产行；manifest=partial |
| 23 | 11.6 | Wave 2 | `pkg/executor/join/apply.rs` | 1777 | 1777 生产行；3 处 SEALDB_* 环境变量；未登记 manifest |
| 24 | 11.3 | Wave 2 | `pkg/executor/cop_client.rs` | 1173 | 1173 生产行；3 处 SEALDB_* 环境变量；manifest=partial |
| 25 | 11.0 | Wave 3 | `pkg/session/brie_s3.rs` | 205 | 4 处 SEALDB_* 环境变量；manifest=partial |
| 26 | 10.9 | Wave 3 | `pkg/infoschema/tables.rs` | 2926 | 2926 生产行；1 个 >=300 行函数；未登记 manifest |
| 27 | 10.9 | Wave 1 | `pkg/planner/core/rule_constant_fold.rs` | 2045 | 2045 生产行；3 处 __sealdb 合成符号；1 处 SEALDB_* 环境变量；manifest=partial |
| 28 | 9.5 | Wave 2 | `pkg/executor/distsql.rs` | 1246 | 1246 生产行；1 个 >=300 行函数；1 处 SEALDB_* 环境变量；未登记 manifest |
| 29 | 9.2 | Wave 3 | `pkg/domain/domain.rs` | 1674 | 1674 生产行；unwrap 密度 38.8/k 行（65 次）；未登记 manifest |
| 30 | 9.0 | Wave 4 | `pkg/parser/ast/ddl.rs` | 2006 | 2006 生产行；1 个 >=300 行函数；未登记 manifest |
| 31 | 8.7 | Wave 2 | `pkg/executor/aggregate/agg_hash_executor.rs` | 1364 | 1364 生产行；2 处 SEALDB_* 环境变量；未登记 manifest |
| 32 | 8.5 | Wave 4 | `pkg/privilege/privilege.rs` | 3252 | 3252 生产行；未登记 manifest |
| 33 | 8.3 | Wave 1 | `pkg/types/datum.rs` | 1648 | 1648 生产行；1 个 >=300 行函数；未登记 manifest |
| 34 | 8.2 | Wave 3 | `pkg/statistics/range_est.rs` | 1595 | 1595 生产行；1 处 SEALDB_* 环境变量；manifest=partial |
