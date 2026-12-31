# 审计卡：pkg/ddl/alter.rs

- **包/层级**：T1 · `sealdb-ddl`（`pkg/ddl` 共 15 文件 18,333 行；待审 `alter.rs` 5,278、`create_table.rs` 4,435、`partition.rs` 3,953）
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读 + E2 扫描）
- **抽样依据**：Wave 3 队列（3 个最大文件）；DDL 完整性注释；`SEALDB_DEBUG_REPART`、`__sealdb_default_expr__nextval`
- **关联账本**：AU-020, AU-021

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/ddl/ddl_api.go`（CreateTable/AlterTable）、`pkg/ddl/table.go`、`pkg/ddl/partition.go`、`pkg/ddl/column.go`、`pkg/ddl/index.go`、`pkg/meta/model` | `pkg/ddl/create_table.rs`、`pkg/ddl/alter.rs`、`pkg/ddl/partition.rs` + `index.rs`(744)/`expr_index.rs`(906)/`view.rs`(864)/`bootstrap.rs`(538) 等 12 文件 |
| 关键函数 | `CreateTable`、`AlterTable`、`onCreateTable`/`onAlterTable` job state 机、`addPartition`/`dropPartition`/`truncatePartition`/`reorganizePartition`/`exchangePartition` | `build_table_info`（create_table.rs:1895）、`build_table_info_with_defaults`（:1990）、`alter_table`（alter.rs:51）、`attach_partitions`（partition.rs:206）、`add_partitions`（:828）、`drop_partitions`（:1089）、`truncate_partitions`（:1182）、`exchange_partition`（:1227）、`reorganize_partitions`/`repartition`/`coalesce_partitions` |
| 执行模型 | 异步 job 队列 + 多 schema state（none→delete-reorg→write-reorg→delete-only→synced） | **同步就地修改**：在 `Domain::execute_ddl` 的域锁内一次完成（见 `domain/domain.rs` 卡） |
| 完备性自述 | 完整功能 | `alter.rs:3` “Completeness wave / not this feature: generated columns, nested subpartition storage, multi-schema-state jobs”；`partition.rs:4` “Completeness wave: reorganize, job states”；`create_table.rs` 无全局注释 |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 在线 DDL | `ALGORITHM=INPLACE/INSTANT` 真正区分；`LOCK=NONE` 保证不阻塞读写；索引回填经 reorg 分批写入与 backfill 进度上报 | `ALTER TABLE ... ALGORITHM/LOCK` **仅接受参数、就地执行**（`alter.rs:2` 注释“ALGORITHM/LOCK (accepted, in-place)”）；`index.rs` `backfill_index` 在一次域锁内完成 | **S2**（语义简化）/ D10 | `LOCK=NONE` 给用户不阻塞承诺但实际持域锁串行 |
| 多 schema state / job | job 表持久化 + owner 调度 + state 迁移 + 回滚 | 单次 `execute_ddl`，`JobState::Synced`/`Cancelled` 二态；job 仅内存（AU-020） | S2 / D10 | 无进度、无取消、无重启续跑 |
| 生成列 | `ALTER TABLE ADD/DROP/MODIFY COLUMN ... GENERATED ALWAYS AS (...)` 全量支持 | **不支持**（`alter.rs:3`）；`alter.rs` 实际含 `ADD/MODIFY COLUMN` 生成列校验（:1703-1706、:287），但文件头自述 generated columns 属 “not this feature” | S2 / D8 | 需按 spec 逐项核对缺口（如 stored/virtual 转换、修改表达式等） |
| 分区 | RANGE/RANGE COLUMNS/LIST/LIST COLUMNS/HASH/KEY、INTERVAL、子分区任意嵌套、REORGANIZE/PARTITION、EXCHANGE | RANGE/HASH/LIST/KEY + 标量表达式键；**RANGE/LIST 下 SUBPARTITION 接受后剥离**，HASH/KEY 下拒绝（`partition.rs:3-4`）；REORGANIZE 有基本实现但 job states 不完整；嵌套子分区存储不完整（`alter.rs:3`） | S2 / D8,D9 | 语义差异可导致数据分布不同 |
| 常量边界求值 | 规划器常量折叠（`unix_timestamp`、`extract` 等） | `evaluate_constant_bounds`（partition.rs:31）**手写兜底** `fold_extract_year`（:151）——注释 `EXTRACT(YEAR FROM '…') is not lowered yet`，即 parser bridge 缺失时手工补丁 | S2 / D1 | 语法桥接不完整导致 DDL 侧专用绕过逻辑 |
| 序列默认值 | `DEFAULT (nextval(seq))` 由 planner/expression 处理 | `ColumnDefault { text, is_expr }` 结构化传递 ADD/MODIFY/CHANGE/ALTER DEFAULT；`is_sequence_default_expr` 直接对真实表达式文本匹配 `nextval(`，不再使用文本哨兵（ADR-0021） | S1 | AU-004 哨兵族已在 DDL 侧消除 |
| 检查约束/外键 | 完整 | 大量校验与错误码对齐（`create_table.rs` 1-1890 行校验函数、`check_builtin_arg_counts`、`check_expr_columns`、`normalize_check_expr`）；FK 覆盖建表侧 | S1 | 校验细度较高，错误码逐条映射 |
| 表达式/函数索引 | 支持 | `expr_index.rs`（906 行）独立实现 | S1/S2 | 本卡未展开 |

### 2.1 关键信号核实（E1）

- `alter.rs:1-5`：文件头明确 “ALGORITHM/LOCK (accepted, in-place)”、“not this feature: generated columns, nested subpartition storage, multi-schema-state jobs”。
- `partition.rs:1-5`：RANGE/HASH/LIST/KEY + 表达式键；SUBPARTITION 处理策略；`Completeness wave: reorganize, job states`。
- `partition.rs:31-66` + `:151` `fold_extract_year`：`sealdb_parser::sqlparser_bridge::lower::parse_expr(&text)` 失败时手工折叠 `EXTRACT(YEAR FROM ...)`，注释 `is not lowered yet`。
- `create_table.rs:1069-1080`：`is_sequence_default_expr` 直接匹配真实 `nextval(` 表达式文本；`DEFAULT_EXPR_MARKER` 已删除（ADR-0021）。
- `partition.rs:3809-3811`：`if !same && std::env::var("SEALDB_DEBUG_REPART").is_ok() { eprintln!(...) }` 调试打印。
- `create_table.rs:42-64`：`DISALLOWED_GENERATED_FUNCS` 静态函数黑名单（TiDB 对应在 `pkg/expression` 生成列白名单/黑名单，属 S1 移植）。

## 3. 性能设计评述（非语言本身）

- **无在线回填**：`ADD INDEX`/`ADD COLUMN` 在单次域锁内同步回填全表（`backfill_index`），大表 DDL 期间阻塞全部会话读（域锁），无分批/限速/进度；TiDB 通过 reorg worker 分批 + 默认限速。
- **分区变更全表重写**：`reorganize_partitions`/`exchange_partition`/`repartition` 需移动/校验行（`validate_exchange_rows`、逐行 `row_passes_checks`/`eval_check_expr` 用字符串解析表达式求值，非编译后表达式），大分区耗时显著。
- **表达式求值路径**：分区交换/检查用 `eval_check_expr(expr_text: &str, ...)`（:1579）每次解析表达式文本，属 O(行数 × 解析开销)。
- **规划/校验**：建表校验为纯 CPU 线性，正常。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| DDL 同步就地执行，接受 ALGORITHM/LOCK 但不具备在线 DDL 语义 | `alter.rs:1-4`；`domain.rs:1201-1245` | S2 / D10 | P1 | E1（AU-020/AU-021） |
| 无多 schema state / 可持久化 job / 取消与重启续跑 | `alter.rs:3`；`domain.rs:152` | S2 / D10 | P1 | E1 |
| 文件头自述 ALTER 生成列不完整、嵌套子分区存储不完整 | `alter.rs:3-5` | S2 / D8 | P1 | E1（AU-021） |
| SUBPARTITION 在 RANGE/LIST 下被剥离（语义丢失） | `partition.rs:3-4` | S2 / D9 | P2 | E1 |
| `EXTRACT(YEAR FROM ...)` 未在 parser bridge lowering，DDL 侧手写 `fold_extract_year` 补丁 | `partition.rs:31-66,151-169` | S2 / D1,D9 | P2 | E1 |
| 序列默认值依赖 `__sealdb_default_expr__` 文本前缀哨兵（已修复，ADR-0021） | `create_table.rs:1069-1080`；`alter.rs` 默认值路径读 `ColumnDefault.is_expr` | S2 / D1 | P2 | E1（AU-004 扩展） |
| `SEALDB_DEBUG_REPART` 调试打印 | `partition.rs:3809` | S1 / D11 | P3 | E1 |

## 5. 结论

- **模块结论**：`simplified`
- **置信度**：中高（文件头自述 + 关键路径已 E1；`create_table.rs` 1,890 行校验细则与 `alter.rs` 全量分支未逐行比对 TiDB 错误码表）
- **未覆盖分支 / 下一步**：
  1. 抽查 `alter_table` 对每类 `AlterTableSpec` 的分派覆盖率（对照 TiDB `AlterTable` 全部 spec）。
  2. 核实 `reorganize_partitions`/`repartition` 实现与 TiDB 的语义差异（数据移动、全局索引重建 `move_recreated_indexes_to_end`）。
  3. 评估大表 `ADD INDEX` 的阻塞时长（Phase 4）。

## 6. 修复记录（2026-12-30，AU-007）

- `pkg/ddl/partition.rs` 的 `SEALDB_DEBUG_REPART` 调试打印已删除（同见 `partition.rs.md` §6）。

## 7. 修复记录（2026-12-31，AU-021，ADR-0017）

- `ALTER TABLE … ALGORITHM` 不再静默忽略：新增 `alter::resolve_alter_algorithm_warnings`，按 TiDB `ResolveAlterTableSpec` / `ResolveAlterAlgorithm` 解析最后出现的 `ALGORITHM` spec；`AddIndex`/`AddForeignKey`/`AddCheck` 支持 `INPLACE`，其余 spec 支持 `INSTANT`；请求 `COPY`/`INPLACE` 可升级时生成 1846 warning（session 汇总到 `QueryResult.warnings`，供 `SHOW WARNINGS` 读取），无法满足时（如 `ADD INDEX … ALGORITHM=INSTANT`）返回 1846 error（新增 `ERR_ALTER_OPERATION_NOT_SUPPORTED_REASON`），并在目标表解析前检查以匹配 TiDB 错误优先级。
- `LOCK` 维持 TiDB 语义：parser 仅接受 `DEFAULT|NONE|SHARED|EXCLUSIVE`，DDL 忽略；真正不阻塞的在线 DDL 仍属在线 DDL 架构缺口。
- 单测：`sealdb-ddl` `alter_algorithm_resolution_matches_tidb`；`sealdb-session` `test_alter_table_algorithm_resolution_warnings_and_error`。

## 8. 修复记录（2026-12-31，AU-004 / AU-021 部分，ADR-0021）

- `AlterTableSpec::ChangeColumn/ModifyColumn/AlterColumnDefault.default` 改为 `Option<ColumnDefault>`；`alter.rs` 的 ADD/MODIFY/CHANGE/ALTER DEFAULT 路径直接消费 `is_expr` 与 `text`，不再读写 `__sealdb_default_expr__` 哨兵。`is_sequence_default_expr` 只接受真实 `nextval(` 文本。

## 9. 修复记录（2027-01-01，AU-021 部分，ADR-0023）

- `ADD COLUMN` 生成列校验改为复用 `validate_generated_expr` 返回的 AST 调用 `validate_generated_json_args`，删除该路径 `if let Ok(parsed) = parse_expr(...)` 的重复解析与静默忽略解析失败行为；生成列禁用函数/变量/行值/窗口检查统一在 `create_table.rs` 的 AST 遍历中完成。
