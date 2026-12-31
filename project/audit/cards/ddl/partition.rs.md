# 审计卡：pkg/ddl/partition.rs

- **包/层级**：T1 · `sealdb-ddl`
- **审计日期**：2026-12-29
- **审计人**：agent（E1 定向精读 + E2 扫描）
- **抽样依据**：Wave 3 队列；3,953 行；`SEALDB_DEBUG_REPART` 信号；文件头完备性自述
- **关联账本**：AU-021

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/ddl/partition.go`（`onAddPartition`/`onDropPartition`/`onTruncateTablePartition`/`onExchangeTablePartition`/`onReorganizePartition`/`repartition`）、`pkg/ddl/partition_expr.go` | `pkg/ddl/partition.rs`（3,953 行）+ `list_partition.rs`（473 行） |
| 关键函数 | 分区键校验、RANGE/LIST/HASH/KEY、SUBPARTITION、EXCHANGE、REORGANIZE、COALESCE | `attach_partitions`（:206）、`validate_partition_expr`（:575）、`validate_clustered_partition_key`（:768）、`validate_unique_indexes_cover_partition_key`（:791）、`add_partitions`（:828）、`drop_partitions`（:1089）、`truncate_partitions`（:1182）、`exchange_partition`（:1227）、`coalesce_partitions`（:2228）、`reorganize_partitions`（:3441）、`repartition`（:3629） |
| 执行模型 | 每个操作对应 DDL job + state 迁移，REORGANIZE 用临时分区 + 分批搬迁 | 同步在 `Domain::execute_ddl` 内完成（见 domain 卡） |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 分区类型 | RANGE / RANGE COLUMNS / LIST / LIST COLUMNS / HASH / KEY，支持表达式键与 COLUMNS | 同集合 + 标量表达式键（`id % 4`、`ABS(id)`），按分区键列名校验（`partition_key_column_names` :749） | S1/S2 | 支持面较完整 |
| SUBPARTITION | RANGE/LIST 可嵌套 RANGE/LIST/HASH/KEY 子分区 | **RANGE/LIST 下接受后剥离**；HASH/KEY 下拒绝（文件头注释） | **S2** / D9 | 语义丢失：子分区被静默丢弃（`partition_create_warnings` 上报 warning） |
| INTERVAL 分区 | INTERVAL 语法糖持久化为扩展分区列表，job query 重写 | `evaluate_interval_bound`（:170）+ `rewrite_interval_query`（:3852），注释对标 TiDB `rewritePartitionQueryString` | S1 | 细节移植 |
| 常量边界 | 规划器做表达式常量折叠 | `evaluate_constant_bounds`（:31）用 `sealdb_expression::eval_expr`；`parse_expr` 失败时 `fold_extract_year`（:151）兜底，注释 `EXTRACT(YEAR FROM '…') is not lowered yet` | **S2** / D1 | parser bridge lowering 缺口在 DDL 层绕过 |
| EXCHANGE PARTITION | 校验行数/CHECK/外键/全局索引后原子交换分区 ID | `exchange_partition`（:1227）+ `validate_exchange_rows`（:1357）+ `exchange_generated_mismatch`（:1409）/`exchange_global_index_mismatch`（:1425）/`exchange_schemas_compatible`（:1456），逐行 `row_passes_checks`（:1537）+ 文本表达式求值 `eval_check_expr`（:1579 每次重新解析 CHECK 表达式） | S2 / D5 | 校验完整但行级 CHECK 计算为“解析字符串表达式” |
| REORGANIZE / REPARTITION | 临时分区 + 原子替换 + 增量切分，可恢复 | `reorganize_partitions`（:3441）、`repartition`（:3629）、`coalesce_partitions`（:2228）；文件头自述 “Completeness wave: reorganize, job states”；`move_recreated_indexes_to_end`（:3817）复刻 TiDB `onReorgPartition` 全局索引重建 | S2 | 同步搬迁、无 job 进度与失败恢复 |
| 分区键与唯一索引约束 | 唯一索引含全部分区键列（GLOBAL 例外） | `validate_unique_indexes_cover_partition_key`（:791）、`validate_clustered_partition_key`（:768） | S1 | 约束校验对齐 |
| LIST 分区 | `LIST COLUMNS`、DEFAULT 分区、类型转换 | 独立 `list_partition.rs`：`convert_list_values`、`validate_list_defs`、`reject_add_when_default_exists` | S1 | 同包移植 |

### 2.1 关键信号核实（E1）

- `partition.rs:1-5` 文件头自述：分区类型、表达式键、SUBPARTITION 策略、`Completeness wave: reorganize, job states`。
- `partition.rs:31-66`：`evaluate_constant_bounds`；`sealdb_parser::sqlparser_bridge::lower::parse_expr(&text)` 失败分支注释 `EXTRACT(YEAR FROM '…') is not lowered yet; fold the common constant form used by RANGE bounds`。
- `partition.rs:1579-1608`：`eval_check_expr` 接收 `expr: &str`，通过 `strip_outer_parens`/字符串比较求值。
- `partition.rs:3809-3811`：`SEALDB_DEBUG_REPART` 调试打印（比较重分区前后定义）。

## 3. 性能设计评述（非语言本身）

- **分区变更全量扫描/搬迁**：`exchange_partition` 读取整个源表验证行（`validate_exchange_rows`），`reorganize_partitions`/`repartition` 搬迁所有行；全程持有域锁（阻塞其他会话）。
- **行级 CHECK 求值**：`eval_check_expr` 对每行重新解析 CHECK 表达式字符串，复杂度 O(行数 × 解析/求值开销)，对比 TiDB 编译表达式一次求值多行。
- **无并发/分批**：与 TiDB reorg worker 池的分批限速不同。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| RANGE/LIST 下 SUBPARTITION 被剥离（语义丢失，仅 warning） | `partition.rs:3-4` | S2 / D9 | P2 | E1 |
| `EXTRACT(YEAR FROM …)` 未经 parser bridge lowering，DDL 手写 `fold_extract_year` 兜底 | `partition.rs:31-66,151-169` | S2 / D1,D9 | P2 | E1 |
| REORGANIZE/REPARTITION 同步执行、无 job 状态/进度/恢复 | `partition.rs:4,3441,3629` | S2 / D10 | P1 | E1（AU-021） |
| EXCHANGE/REORG 行级校验与 CHECK 求值为逐行重新解析表达式文本 | `partition.rs:1357-1608` | S2 / D5 | P2 | E1 |
| `SEALDB_DEBUG_REPART` 调试输出 | `partition.rs:3809` | S1 / D11 | P3 | E1 |

## 5. 结论

- **模块结论**：`simplified`
- **置信度**：中高（关键路径 E1；`reorganize_partitions`/`repartition` 全量数据搬迁与 `add_partitions` 细节未逐行核）
- **未覆盖分支 / 下一步**：核对 `reorganize_partitions` 对 `RANGE COLUMNS`/表达式键的支持边界；大分区 EXCHANGE 实测耗时（Phase 4）。

## 6. 修复记录（2026-12-30，AU-007 / AU-021 部分）

- 已删除 `SEALDB_DEBUG_REPART` 调试打印；DDL 路径不再读取该环境变量。
- AU-021 其余 DDL 完整性缺口（SUBPARTITION 剥离、REORG 同步执行、文本级 CHECK 校验等）仍 open。


## 7. 修复记录（2026-12-31，ADR-0016 / AU-021 部分）

- **移除 `fold_extract_year` 绕过**：`evaluate_constant_bounds` 仅调用 `parse_expr` + `eval_expr`；`EXTRACT(YEAR FROM '…')` 复用 parser bridge 的 `Expr::Extract` lowering，新增 parser 单测 `parse_expr_lowers_extract_without_ddl_fallback`；集成套件 `ddl/db_partition` 的 `TestRangeExpressions` 通过。
- **CHECK 预编译求值**：`validate_exchange_rows` 在校验前把两侧表的 ENFORCED CHECK 各解析一次为 `CompiledCheck`，逐行调用 `sealdb_expression::eval_expr_with_row`；仅 FALSE 拒绝、NULL 通过，错误向上传播，删除字符串比较器 `eval_check_expr`/`resolve_check_operand`/`strip_outer_parens`。
- **残余**：SUBPARTITION 剥离、REORGANIZE/REPARTITION 同步执行与 job 状态/进度仍 open（AU-021）。
