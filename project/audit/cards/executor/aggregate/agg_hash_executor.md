# 审计卡：pkg/executor/aggregate/agg_hash_executor.rs（含 `agg_spill.rs`）

- **包/层级**：T1 · `sealdb-executor`（aggregate）
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读，Phase 2 / Wave 2）
- **抽样依据**：文件大小（1,364 行 / `agg_spill.rs` 20 行）、2 处 `SEALDB_*`（`SEALDB_DEBUG_AGG`、+ `SEALDB_SPILL_MEM_ROWS` 经 `chunk::row_in_disk`）、2 个 ≥300 行函数
- **关联账本**：AU-015

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/executor/aggregate/aggregate.go`（`HashAggExec`）+ `pkg/executor/aggregate/aggspill/*` | `pkg/executor/aggregate/agg_hash_executor.rs`（1,364 行）+ `agg_spill.rs`（20 行）+ `pkg/util/chunk/row_in_disk.rs` |
| 行数（非测试） | HashAgg + 并发 partial agg + spill 体系数千行 | ~1,400 行 |
| 关键类型 | `HashAggExec`、`partialHashAggLabel`、`aggWorker`、`spillDisk`、`Chunk` | `HashAggExec` :39、`GroupState`、`OutputItem`、`DataInDiskByRows` |
| 关键函数 | `Next`、`execute`（并发 worker + partial agg）、`spill`、`restore` | `new_with_from_columns`、`open`、`next`、`aggregate_rows`、`write_partition` |
| 调用链 | `builder → HashAggExec → 并发 worker 计算 partial → 合并 → 可选 spill/restore` | `builder → HashAggExec::open → 单线程聚合（超 mem_limit 时单层 16 分区落临时文件）→ next 一次输出` |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 数据结构 | 按分组键哈希表 + `aggFuncs` 接口 + spill 分片 | `HashMap<String, usize>`（键为 `encode_group_key` 编码后的字符串 :1338）+ `Vec<Box<dyn AggFunc>>` | S1 | 哈希键编码为 `String` 而非 bytes/slice，分配与哈希成本更高 |
| 主流程 | 并发 partial HashAgg → 合并；内存超限 spill/restore | 单线程聚合；`open()` 中缓冲行数达到 `mem_limit` 后转 16 分区落盘再逐分区 restore（:440-470） | S2 | 单层 spill；头注自述“not this feature: recursive spill / parallel workers, sorted GROUP BY StreamAgg, GROUP BY expressions, ROLLUP/CUBE…” |
| 内存阈值 | `tidb_mem_quota_query` / `tidb_mem_quota_aggregate`（字节） | `mem_row_limit()` 读 `SEALDB_SPILL_MEM_ROWS`（**行数**，默认 `usize::MAX` 即不 spill）；`ROLLUP` 时强制 `usize::MAX`（:250-253） | S2 | 默认不触发 spill，即默认全内存物化 |
| 并发 | worker 池并行 partial agg | 单线程（头注自述） | S2 | — |
| 边界语义 | GROUP BY collation、ROLLUP（Expand）、HAVING、ONLY_FULL_GROUP_BY | `group_collations` 对齐 collation 分组；`rollup_levels` 内联实现 Expand 语义（非独立算子）；`resolve_having_agg_args` 等 | S1/S2 | 语义覆盖较全，但 ROLLUP 走 HashAgg 内联（与 EXPLAIN 渲染 Expand 脱节，见 AU-002） |
| 算法复杂度 | O(rows × workers) + 溢出 I/O | O(rows) 串行 + 可选 16 分区 I/O；`partition_index` 用 `format!("{key:?}")` 做分片哈希（:32-37 `row_in_disk.rs`） | S2 | Debug 格式化做分区键，开销大且依赖 Debug 表示（潜在碰撞/语义脆弱） |

### 2.1 关键信号核实（E1）

- 文件头 :1-3 自述缺少：sorted StreamAgg、递归多轮 spill、并行 worker、GROUP BY 表达式（注：代码后来已支持表达式分组，注释可能过时）、ROLLUP/CUBE（后来已内联 ROLLUP）、AVG decimal scale。
- `mem_row_limit()`（`pkg/util/chunk/row_in_disk.rs:24-30`）：读 `SEALDB_SPILL_MEM_ROWS`，默认 `usize::MAX` → **正常部署永不 spill**。
- `spilled` 仅用于测试/观测（:411-412）。
- `SEALDB_DEBUG_AGG` :230/:379 调试打印。
- `open` :445-475 把所有输入行先读入 `buf`，超限才落盘；`aggregate_rows` 输出写 `self.rows`（:517+），`next` :486-505 一次性全部输出。

## 3. 性能设计评述（非语言本身）

- **执行模型**：TiDB HashAgg 采用并发 partial aggregation（多 worker 各自建哈希表，最终合并）并可 spill；SealDB 单线程、默认全内存、单层 spill，且 `next()` 全量输出。
- **资源与退化风险**：
  - 默认 `usize::MAX` 阈值使大 GROUP BY 会无限占用内存直至 OOM（D7）；
  - spill 分区哈希用 `format!("{key:?}")`，对字节/Decimal/Time 等键既慢又依赖 Debug 稳定性；
  - 哈希表键为 `String`，高基数聚合每行一次 `String` 分配；
  - 无有序 GROUP BY StreamAgg（仅 `agg_stream_executor.rs` 对标量聚合做薄包装 `HashAggExec`），SELECT 端无 `tidb_hashagg_partial_concurrency` 对应。
- **算法/数据结构**：`agg_spill` 仅 20 行，只是分区包装；与 TiDB `aggspill`（分片读写、编码、恢复、多轮）差距显著。
- **实测证据**：待 Phase 4（高基数 GROUP BY 内存峰值/耗时）。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| HashAgg 单线程、无 partial aggregation 合并 | `agg_hash_executor.rs:1-3,417-475` | S2 / D5 | P1 | E1 |
| spill 默认关闭（`SEALDB_SPILL_MEM_ROWS` 缺省为 `usize::MAX`），仅单轮 16 分区，无递归 spill | `pkg/util/chunk/row_in_disk.rs:24-30`；`agg_hash_executor.rs:250-253,440-475`；`agg_spill.rs:1-2` | S2 / D5,D7 | P1 | E1 |
| spill 分区哈希使用 `format!("{key:?}")`（Debug 字符串化） | `pkg/util/chunk/row_in_disk.rs:32-37` | S2 / D5,D7 | P2 | E1 |
| `ROLLUP` 内联于 HashAgg，无独立 `Expand` 算子（执行与 EXPLAIN 渲染不同） | `agg_hash_executor.rs:71-76,248-253` | S2 / D3,D5 | P2 | E1 |
| 无有序 GROUP BY StreamAgg 实现（标量 `StreamAggExec` 仅薄包装 `HashAggExec`） | 头注 `agg_hash_executor.rs:2`；`agg_stream_executor.rs` | S2 / D4,D5 | P2 | E1 |
| 分组哈希键编码为 `String`（每行分配） | `agg_hash_executor.rs:542,1338` | S1 / D5 | P3 | E1 |

## 5. 结论

- **模块结论**：`simplified`
- **置信度**：中高（执行模型、spill 触发条件与实现、ROLLUP 内联、哈希键类型经 E1 精读）
- **未覆盖分支 / 下一步**：
  1. 确认 `aggregate_rows` 与 TiDB 在 NULL/空组/`COUNT(DISTINCT)`/多参数聚合/窗口边界上的语义一致性。
  2. Phase 4 量化高基数 GROUP BY 的内存峰值与 spill 开销。

## 6. 复核更新（2026-12-30，AU-015 部分修复）

- **分组键**：`HashMap<String, usize>` 改为 `HashMap<Vec<u8>, usize>`；`encode_group_key` 输出结构化字节键（变体标签 + 长度前缀/固定宽度，`Bytes` collation 折叠到排序键，ENUM 用 ordinal，NaN 归一化），`encode_group_level_key` 为 ROLLUP level 增加前缀；不再逐行 `Debug` 格式化成 `String`。
- **增量分组与流式 spill 叶子**：新增 `AggState`（`groups` + `group_index`）与 `feed_row`/`flush_agg_state`，内存路径与 spill 分区文件均逐行喂入分组状态，`aggregate_partition_file` 用 `DataInDiskByRows::next_row` 流式读取，不再 `read_all` 整分区。
- **多轮递归 spill**：`aggregate_finished_partitions` 对 `len > mem_limit` 的分区再切 `SPILL_PARTITION_NUM=16` 个子分区（`MAX_AGG_SPILL_ROUNDS=4`）；若重新分区无进展（所有行仍落入同一子分区）或已达轮次上限，则直接流式聚合该分区，避免无效循环。
- **分区哈希**：`pkg/util/chunk/row_in_disk.rs::partition_index` 改为 `hash_datum` 结构化哈希（与 spill 文件编码 tag 对齐，NaN 归一化，无 `format!("{key:?}")` 分配）；HashJoin spill 与 HashAgg spill 共用。
- **调试清理**：删除 `agg_hash_executor.rs`（2 处）与 `builder.rs`（1 处）的 `SEALDB_DEBUG_AGG` 热路径 env 读取与 stderr 调试；文件头与 `agg_spill.rs` 注释更新为当前能力/缺口（不再自述 ROLLUP 不支持）。
- **测试**：新增 `test_hash_agg_recursive_spill_matches_in_memory`（12 组 × 3 行、`with_mem_limit(2)` 触发多轮分区）、`test_group_key_distinguishes_types_and_folds_collations`（类型区分 + collation 折叠）及 `test_partition_index_structural_types`；`cargo test -p sealdb-executor aggregate::` 4/4、`cargo test -p sealdb-util chunk::` 4/4、全 workspace 单测、`./tests/integrationtest/run-tests.sh -s memory`（`PASS: memory=255 tikv=0 skipped=0`）、`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 与 `audit_gate.py` 通过。
- **仍为 open 的残余**：并行 partial aggregation worker / `AggFunc` 部分状态序列化；`SEALDB_SPILL_MEM_ROWS` 默认仍 `usize::MAX`（未以 `tidb_mem_quota_query` 驱动）；ROLLUP 内联无独立 Expand。

## 7. 复核更新（2027-01-01，AU-015 部分修复）

- **有序流式 StreamAgg**：`StreamAggExec` 构造 `HashAggExec::into_streaming()` 启用有序流式路径（`streaming && rollup_levels == 0`）。`open()` 只打开子执行器并展开 `*`，不再读取/缓冲全部输入；`next()` 经 `next_stream_row()` 逐行拉取子节点 Chunk（单块缓存于 `stream_chunk`），用 `encode_group_key` 与当前组键比较；键变化时通过既有 `push_group`（复用 HAVING、表达式/子查询输出、ORDER BY 附加列、schema 与聚合函数终止逻辑）冲刷上一组，并按 `STREAM_AGG_CHUNK_ROWS = 1024` 分批产出 Chunk。标量聚合（无 `GROUP BY`）同样增量累计，空输入仍产出单行空聚合结果；`record_scalar_agg_input_rows` 在流结束记录输入行数。
- **ROLLUP 回退**：`WITH ROLLUP` 仍走原 `HashAgg` 全量分组路径（`rollup_levels > 0` 时不进入流式分支），保持多 grouping-set 展开语义。
- **聚合状态线程安全**：`AggFunc` trait 增加 `Send` 约束，使持久化在 `HashAggExec` 的流式 `GroupState` 满足 `Executor: Send`。
- **测试**：新增 `test_stream_agg_groups_across_chunks_without_open_materialization`（跨 Chunk 分组、`open()` 不消费子节点、分组输出保持输入键序）、`test_stream_agg_scalar_and_empty_input`（跨 Chunk 标量聚合与空输入单行结果）、`test_stream_agg_emits_many_groups_in_bounded_chunks`（2,500 个分组按 1024 行分批产出）。
- **仍为 open 的残余**：并行 partial aggregation worker / `AggFunc` 部分状态序列化；`SEALDB_SPILL_MEM_ROWS` 默认仍 `usize::MAX`（未以 `tidb_mem_quota_query` 驱动）；ROLLUP 内联无独立 Expand；流式路径未计费 `tidb_mem_quota_aggregate`。
