# Rewrite Audit — Phase 0 自动扫描基线

- 生成时间：2026-12-29T00:12:12+00:00
- Rust root：`/Users/wslu/work/github/db/sealdb/sealdb`
- TiDB root：`/Users/wslu/work/github/db/pingcap/tidb`
- 复现命令：`python3 project/scripts/audit_scan.py --rust-root . --tidb-root <path-to-tidb> --json <json> --md <md>`
- 说明：本报告为**启发式扫描**，仅用于生成 Phase 1/2 候选清单；S/P 定性与模块结论必须经 E1 精读（见 `project/rewrite-audit.md`）。

## 1. 总览

| 指标 | 数值 |
|---|---:|
| Rust 文件数 | 302 |
| Rust 总行数 | 312964 |
| 生产代码行数（不含尾部测试模块） | 296306 |
| 测试代码行数（近似） | 16658 |
| Rust 非空行数 | 303715 |
| 生产函数总数（启发式） | 7165 |
| 函数 >= 300 行 | 66 |
| 函数 >= 1000 行 | 18 |
| 测试属性数（#[test]/#[tokio::test]） | 498 |
| 含测试的文件数 | 98 |
| #[ignore] 数 | 0 |
| 生产代码 `unwrap()`/`expect()` 数 | 838 |
| 测试代码 `unwrap()`/`expect()` 数 | 1826 |
| `todo!()`/`unimplemented!()` 数 | 0 |
| `panic!()` 数 | 0 |
| `unsafe` 关键字数 | 0 |
| `current_db_name()` 引用数 | 33 |
| DB 名门控数（含别名写法） | 18 |
| `__SEALDB_*` 内部符号引用数 | 171 |
| `SEALDB_*` 环境变量读取数（仅 env::var 等） | 112 |

### 1.1 Parity manifest 摘要

| 项 | 值 |
|---|---:|
| baseline | `v8.5.8` |
| mapped files | 188 |
| rust_only | 61（43986 行） |
| status `partial` | 159 |
| status `ported` | 3 |
| status `reimplemented` | 4 |
| status `stub` | 22 |

## 2. 包级分布（按 Rust 行数降序）

| 包 | 文件 | 行数 | 测试 | unwrap/expect | DB 门控 | synthetic | TiDB 文件 | TiDB 行数 | 行数比 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `pkg/planner` | 62 | 119341 | 64 | 26 | 18 | 9 | 216 | 107511 | 1.11x |
| `pkg/executor` | 51 | 38191 | 21 | 22 | 0 | 4 | 185 | 98789 | 0.39x |
| `pkg/parser` | 27 | 37782 | 81 | 149 | 0 | 126 | 59 | 62473 | 0.60x |
| `pkg/session` | 13 | 37681 | 134 | 397 | 0 | 20 | 17 | 12726 | 2.96x |
| `pkg/ddl` | 15 | 18333 | 5 | 23 | 0 | 2 | 112 | 57303 | 0.32x |
| `pkg/expression` | 19 | 18269 | 27 | 20 | 0 | 10 | 106 | 79638 | 0.23x |
| `pkg/infoschema` | 5 | 9053 | 0 | 0 | 0 | 0 | 22 | 13262 | 0.68x |
| `pkg/statistics` | 7 | 5483 | 31 | 32 | 0 | 0 | 79 | 25512 | 0.21x |
| `pkg/store` | 17 | 5307 | 42 | 1 | 0 | 0 | 82 | 30912 | 0.17x |
| `pkg/types` | 5 | 4775 | 20 | 0 | 0 | 0 | 29 | 18048 | 0.26x |
| `pkg/meta` | 10 | 4606 | 11 | 0 | 0 | 0 | 20 | 10829 | 0.43x |
| `pkg/privilege` | 3 | 3268 | 0 | 52 | 0 | 0 | 11 | 4674 | 0.70x |
| `pkg/util` | 27 | 3117 | 27 | 17 | 0 | 0 | 291 | 82359 | 0.04x |
| `pkg/domain` | 4 | 1905 | 7 | 65 | 0 | 0 | 28 | 11016 | 0.17x |
| `pkg/server` | 5 | 1773 | 12 | 6 | 0 | 0 | 39 | 16465 | 0.11x |
| `pkg/kv` | 5 | 1304 | 8 | 18 | 0 | 0 | 15 | 3324 | 0.39x |
| `pkg/errno` | 3 | 918 | 0 | 0 | 0 | 0 | 3 | 2534 | 0.36x |
| `pkg/bindinfo` | 4 | 800 | 1 | 9 | 0 | 0 | 10 | 2327 | 0.34x |
| `pkg/tablecodec` | 2 | 438 | 4 | 0 | 0 | 0 | 2 | 2103 | 0.21x |
| `pkg/sessiontxn` | 7 | 310 | 0 | 1 | 0 | 0 | 15 | 2976 | 0.10x |
| `cmd/tidb-server` | 1 | 120 | 0 | 0 | 0 | 0 | 2 | 985 | 0.12x |
| `pkg/config` | 1 | 107 | 2 | 0 | 0 | 0 | 3 | 1724 | 0.06x |
| `pkg/distsql` | 6 | 78 | 1 | 0 | 0 | 0 | 4 | 2480 | 0.03x |
| `pkg/sessionctx` | 2 | 4 | 0 | 0 | 0 | 0 | 19 | 15922 | 0.00x |
| `pkg/table` | 1 | 1 | 0 | 0 | 0 | 0 | 18 | 9578 | 0.00x |

### 2.1 TiDB 存在但 Rust 侧无同名顶层包

| TiDB 包 | 非测试 .go 文件 | 非测试 Go 行数 | 测试 .go 文件 |
|---|---:|---:|---:|
| `cmd/benchdb` | 1 | 312 | 0 |
| `cmd/benchkv` | 1 | 144 | 0 |
| `cmd/benchraw` | 1 | 90 | 0 |
| `cmd/ddltest` | 0 | 0 | 5 |
| `cmd/importer` | 8 | 1508 | 1 |
| `cmd/mirror` | 1 | 346 | 0 |
| `cmd/pluginpkg` | 1 | 164 | 0 |
| `pkg/autoid_service` | 1 | 611 | 1 |
| `pkg/disttask` | 59 | 14593 | 45 |
| `pkg/errctx` | 1 | 266 | 1 |
| `pkg/extension` | 9 | 1034 | 6 |
| `pkg/keyspace` | 1 | 71 | 1 |
| `pkg/lightning` | 92 | 37780 | 74 |
| `pkg/lock` | 2 | 198 | 0 |
| `pkg/metrics` | 25 | 3654 | 3 |
| `pkg/owner` | 2 | 944 | 3 |
| `pkg/param` | 1 | 32 | 0 |
| `pkg/plugin` | 7 | 1137 | 8 |
| `pkg/resourcegroup` | 6 | 1974 | 5 |
| `pkg/resourcemanager` | 14 | 1517 | 6 |
| `pkg/structure` | 5 | 963 | 2 |
| `pkg/telemetry` | 5 | 1046 | 3 |
| `pkg/testkit` | 19 | 2901 | 3 |
| `pkg/timer` | 13 | 3994 | 12 |
| `pkg/ttl` | 20 | 7241 | 25 |

> 注：TiDB Go 行数包含生成代码（如 `pkg/parser/parser.go`），且不含 `_test.go`；行数比仅用于发现量级异常，不用于判定简化程度。

## 3. 大文件 Top 20

| 文件 | 行数 | 函数 | >=300 行函数 | unwrap/expect |
|---|---:|---:|---:|---:|
| `pkg/planner/core/planbuilder.rs` | 63992 | 1154 | 16 | 7 |
| `pkg/session/session.rs` | 34571 | 634 | 5 | 395 |
| `pkg/parser/sqlparser_bridge/lower.rs` | 25778 | 572 | 7 | 147 |
| `pkg/planner/core/explain.rs` | 19210 | 334 | 10 | 3 |
| `pkg/expression/evaluator.rs` | 15657 | 460 | 3 | 6 |
| `pkg/executor/builder.rs` | 8822 | 192 | 3 | 6 |
| `pkg/planner/core/rule_predicate_push_down.rs` | 5310 | 82 | 1 | 0 |
| `pkg/ddl/alter.rs` | 5278 | 94 | 3 | 3 |
| `pkg/executor/insert.rs` | 4569 | 114 | 2 | 2 |
| `pkg/infoschema/metric_tables.rs` | 4465 | 0 | 0 | 0 |
| `pkg/ddl/create_table.rs` | 4435 | 120 | 1 | 2 |
| `pkg/ddl/partition.rs` | 3953 | 79 | 1 | 15 |
| `pkg/planner/core/rule_semi_join.rs` | 3712 | 80 | 0 | 2 |
| `pkg/planner/core/explain_physical_plan.rs` | 3577 | 4 | 1 | 0 |
| `pkg/privilege/privilege.rs` | 3252 | 98 | 0 | 52 |
| `pkg/executor/show.rs` | 3224 | 35 | 2 | 6 |
| `pkg/executor/update.rs` | 2999 | 63 | 0 | 0 |
| `pkg/infoschema/tables.rs` | 2926 | 54 | 1 | 0 |
| `pkg/planner/core/explain_cascades_integration.rs` | 2631 | 3 | 1 | 0 |
| `pkg/parser/parser.rs` | 2535 | 25 | 0 | 0 |

## 4. 大函数 Top 20（启发式括号匹配）

| 函数 | 文件:行 | 行数 |
|---|---|---:|
| `explain_physical_plan` | `pkg/planner/core/explain_physical_plan.rs:9-3532` | 3524 |
| `emit_cop_children` | `pkg/planner/core/explain.rs:9102-12329` | 3228 |
| `execute_one_inner` | `pkg/session/session.rs:1881-4848` | 2968 |
| `eval_func` | `pkg/expression/evaluator.rs:2783-5644` | 2862 |
| `explain_cascades_integration` | `pkg/planner/core/explain_cascades_integration.rs:28-2631` | 2604 |
| `push_into` | `pkg/planner/core/rule_predicate_push_down.rs:102-2435` | 2334 |
| `build` | `pkg/executor/builder.rs:44-1917` | 1874 |
| `explain_planner_integration` | `pkg/planner/core/explain_planner_integration.rs:38-1824` | 1787 |
| `build_with_schema_inner` | `pkg/planner/core/planbuilder.rs:334-2106` | 1773 |
| `inl_join_hint_plan` | `pkg/planner/core/planbuilder.rs:49896-51472` | 1577 |
| `build_agg_plan` | `pkg/planner/core/planbuilder.rs:34222-35682` | 1461 |
| `access_plan_inner` | `pkg/planner/core/planbuilder.rs:60034-61442` | 1409 |
| `open` | `pkg/executor/show.rs:109-1417` | 1309 |
| `apply_set` | `pkg/session/session.rs:18032-19312` | 1281 |
| `walk_with_parent` | `pkg/planner/core/explain.rs:6759-7863` | 1105 |
| `check_privilege` | `pkg/session/session.rs:5449-6536` | 1088 |
| `alter_table` | `pkg/ddl/alter.rs:51-1131` | 1081 |
| `explain_planner_issue` | `pkg/planner/core/explain_planner_issue.rs:28-1039` | 1012 |
| `est_rows_inner` | `pkg/planner/core/explain.rs:17404-18244` | 841 |
| `explain_index_casetest` | `pkg/planner/core/explain_index_casetest.rs:19-753` | 735 |

## 5. 风险信号（候选线索）

### 5.1 EXPLAIN 固定形状/文本门控

| 文件 | 行数 | 函数 | `.contains("` 门控 | `ExplainRow {` 字面量 | DB 门控 |
|---|---:|---:|---:|---:|---:|
| `pkg/planner/core/explain.rs` | 19210 | 334 | 52 | 60 | 9 |
| `pkg/planner/core/explain_physical_plan.rs` | 3577 | 4 | 0 | 1 | 1 |
| `pkg/planner/core/explain_cascades_integration.rs` | 2631 | 3 | 0 | 1 | 1 |
| `pkg/planner/core/explain_planner_integration.rs` | 1871 | 4 | 4 | 0 | 2 |
| `pkg/planner/core/explain_join_reorder2.rs` | 1196 | 1 | 7 | 1 | 1 |
| `pkg/planner/core/explain_planner_issue.rs` | 1039 | 3 | 37 | 4 | 2 |
| `pkg/planner/core/explain_index_casetest.rs` | 753 | 2 | 0 | 0 | 1 |
| `pkg/planner/core/explain_tpch.rs` | 65 | 4 | 0 | 0 | 1 |

### 5.2 `current_db_name()` 门控（共 18 条）

| 文件:行 | 写法 | 操作 | 库名 |
|---|---|---|---|
| `pkg/planner/core/explain.rs:2892` | `current_db` | `!=` | `explain_cte` |
| `pkg/planner/core/explain.rs:3217` | `current_db` | `!=` | `explain_cte` |
| `pkg/planner/core/explain.rs:3290` | `current_db` | `!=` | `explain_cte` |
| `pkg/planner/core/explain.rs:4254` | `current_db` | `!=` | `executor__expand` |
| `pkg/planner/core/explain.rs:4626` | `current_db` | `!=` | `explain_complex` |
| `pkg/planner/core/explain.rs:4808` | `current_db` | `!=` | `planner__core__plan` |
| `pkg/planner/core/explain.rs:4959` | `current_db` | `!=` | `executor__executor` |
| `pkg/planner/core/explain.rs:5011` | `current_db` | `==` | `executor__issues` |
| `pkg/planner/core/explain.rs:5127` | `current_db` | `!=` | `executor__executor` |
| `pkg/planner/core/explain_cascades_integration.rs:32` | `current_db` | `!=` | `planner__cascades__integration` |
| `pkg/planner/core/explain_index_casetest.rs:23` | `current_db` | `!=` | `planner__core__casetest__index__index` |
| `pkg/planner/core/explain_join_reorder2.rs:24` | `current_db` | `!=` | `planner__core__join_reorder2` |
| `pkg/planner/core/explain_physical_plan.rs:10` | `current_db` | `!=` | `planner__core__casetest__physicalplantest__physical_plan` |
| `pkg/planner/core/explain_planner_integration.rs:42` | `current_db` | `!=` | `planner__core__integration` |
| `pkg/planner/core/explain_planner_integration.rs:1831` | `current_db` | `!=` | `planner__core__integration` |
| `pkg/planner/core/explain_planner_issue.rs:34` | `db_alias` | `!=` | `planner__core__issuetest__planner_issue` |
| `pkg/planner/core/explain_planner_issue.rs:34` | `db_alias` | `!=` | `test` |
| `pkg/planner/core/explain_tpch.rs:50` | `eq_ignore_ascii_case` | `==` | `tpch50` |

### 5.3 `__SEALDB_*` 内部合成符号

| 符号 | 引用次数 |
|---|---:|
| `__sealdb_misc__` | 39 |
| `__SEALDB_VARCOLL` | 11 |
| `__sealdb_role__` | 9 |
| `__sealdb_temporary` | 7 |
| `__sealdb_interval_composite` | 6 |
| `__sealdb_stale_txn` | 6 |
| `__sealdb_bang` | 5 |
| `__sealdb_user__` | 5 |
| `__sealdb_seq__` | 5 |
| `__SEALDB_ASSIGN` | 4 |
| `__sealdb_binding__` | 4 |
| `__SEALDB_GETVAR` | 3 |
| `__sealdb_interval` | 3 |
| `__sealdb_character_set__` | 3 |
| `__sealdb_assign` | 3 |
| `__sealdb_load__` | 2 |
| `__sealdb_zerofill__` | 2 |
| `__sealdb_char_using` | 2 |
| `__sealdb_auto_random_` | 2 |
| `__sealdb_asof` | 2 |

### 5.4 `SEALDB_*` 环境变量读取（Top 20）

| 变量 | 引用次数 |
|---|---:|
| `SEALDB_DEBUG_MV` | 10 |
| `SEALDB_DBG_PLAN` | 10 |
| `SEALDB_DEBUG_IM` | 9 |
| `SEALDB_DEBUG_SORT` | 6 |
| `SEALDB_RANGE_DEBUG` | 4 |
| `SEALDB_DEBUG_AGG` | 3 |
| `SEALDB_DEBUG_UNION` | 3 |
| `SEALDB_SEQ_DEBUG` | 3 |
| `SEALDB_DEBUG_EST` | 3 |
| `SEALDB_DEBUG_IDS` | 3 |
| `SEALDB_IM_DEBUG` | 2 |
| `SEALDB_DEBUG_SUBQ` | 2 |
| `SEALDB_DEBUG_TZ` | 2 |
| `SEALDB_DEBUG_FOLD` | 2 |
| `SEALDB_DEBUG_MEP` | 2 |
| `SEALDB_DEBUG_CAST` | 2 |
| `SEALDB_DEBUG_COERCE` | 2 |
| `SEALDB_DEBUG_EXPRJOIN` | 2 |
| `SEALDB_DEBUG_REPART` | 1 |
| `SEALDB_DEBUG_PROJ` | 1 |

### 5.5 库名常量门控（golden schema 守卫，扫描盲区补强）

| 文件:行 | 常量 | 库名 |
|---|---|---|
| `pkg/executor/builder.rs:4588` | `SEALDB_VARCOLL_FN` | `__SEALDB_VARCOLL` |
| `pkg/meta/meta.rs:14` | `DB_PREFIX` | `DB` |
| `pkg/parser/sqlparser_bridge/lower.rs:2613` | `SHOW_CREATE_DB_SCHEMA` | `__sealdb_db__` |
| `pkg/parser/sqlparser_bridge/lower.rs:2805` | `SEALDB_INTERVAL_FN` | `__sealdb_interval_fn` |
| `pkg/parser/sqlparser_bridge/lower.rs:7346` | `SEALDB_BANG_FN` | `__sealdb_bang` |
| `pkg/parser/sqlparser_bridge/lower.rs:7348` | `SEALDB_CHARSET_FN` | `__sealdb_charset` |
| `pkg/parser/sqlparser_bridge/lower.rs:7350` | `SEALDB_CAST_CHARSET_FN` | `__sealdb_cast_charset` |
| `pkg/parser/sqlparser_bridge/lower.rs:7353` | `SEALDB_CHAR_USING_FN` | `__sealdb_char_using` |
| `pkg/session/hint_casetest.rs:13` | `DB` | `planner__core__casetest__hint__hint` |
| `pkg/session/integration_casetest.rs:12` | `DB` | `planner__core__casetest__integration` |
| `pkg/session/join_reorder_through_projection.rs:14` | `DB` | `planner__core__join_reorder_through_projection` |
| `pkg/session/rule_join_reorder_casetest.rs:14` | `DB` | `planner__core__casetest__rule__rule_join_reorder` |

### 5.6 `include_str!` 内嵌夹具数据

| 引用文件:行 | 数据文件 | 目标行数 | 目标存在 |
|---|---|---:|---|
| `pkg/session/rule_join_reorder_casetest.rs:17` | `rule_join_reorder_casetest_data.txt` | 7602 | 是 |
| `pkg/session/hint_casetest.rs:16` | `hint_casetest_data.txt` | 1852 | 是 |
| `pkg/session/integration_casetest.rs:31` | `integration_casetest_data.txt` | 1655 | 是 |
| `pkg/session/join_reorder_through_projection.rs:17` | `join_reorder_through_projection_data.txt` | 1332 | 是 |
| `pkg/planner/core/explain_tpch.rs:26` | `explain_tpch_data.txt` | 407 | 是 |

### 5.7 生产代码 `unwrap()`/`expect()` 最多的文件（Top 15）

| 文件 | 生产次数 | 测试次数 | 行数 | 密度（每千生产行） |
|---|---:|---:|---:|---:|
| `pkg/session/session.rs` | 395 | 906 | 34571 | 13.8 |
| `pkg/parser/sqlparser_bridge/lower.rs` | 147 | 17 | 25778 | 5.8 |
| `pkg/domain/domain.rs` | 65 | 7 | 1741 | 38.7 |
| `pkg/privilege/privilege.rs` | 52 | 0 | 3252 | 16.0 |
| `pkg/statistics/handle/mod.rs` | 30 | 0 | 697 | 46.0 |
| `pkg/ddl/partition.rs` | 15 | 0 | 3953 | 3.8 |
| `pkg/kv/mem.rs` | 15 | 89 | 1020 | 18.5 |
| `pkg/planner/core/plan_cache_instance.rs` | 8 | 0 | 170 | 66.1 |
| `pkg/planner/core/planbuilder.rs` | 7 | 0 | 63992 | 0.1 |
| `pkg/util/chunk/tipb_codec.rs` | 7 | 2 | 306 | 25.2 |
| `pkg/expression/evaluator.rs` | 6 | 18 | 15657 | 0.4 |
| `pkg/executor/builder.rs` | 6 | 0 | 8822 | 0.7 |
| `pkg/executor/show.rs` | 6 | 0 | 3224 | 1.9 |
| `pkg/expression/encryption.rs` | 6 | 6 | 365 | 21.7 |
| `pkg/bindinfo/binding_cache.rs` | 6 | 0 | 121 | 49.6 |

## 6. 结论与下一步

- 本报告只提供度量与候选；Phase 1 需逐条确认 5.1–5.7 的误报，并补齐 TiDB→SealDB 符号/调用链候选。
- 优先精读：T1 中 >1000 行文件、`explain*.rs`、DB 名门控、超大函数、`session.rs`/`planbuilder.rs`/`evaluator.rs` 等热点。
- 对照卡模板：`project/audit/CARD_TEMPLATE.md`；账本：`project/audit/ledger.md`。
