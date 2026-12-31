# 审计卡：pkg/executor/distsql.rs

- **包/层级**：T1 · `sealdb-executor`
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读，Phase 2 / Wave 2）
- **抽样依据**：文件大小（1,246 行）、1 处 `SEALDB_*`（`SEALDB_IM_DEBUG`）、manifest 未登记
- **关联账本**：AU-014

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/executor/distsql.go`（`IndexLookUpExecutor`、`IndexReaderExecutor`）+ `pkg/executor/index_merge_reader.go`（`IndexMergeReaderExecutor`） | `pkg/executor/distsql.rs`（1,246 行，含 `IndexLookUpExecutor` :40 与 `IndexMergeExecutor` :487） |
| 行数（非测试） | 两个 Go 文件合计数千行 + 并发 worker 池 | 1,246 行 |
| 关键类型 | `IndexLookUpExecutor`、`IndexReaderExecutor`、`IndexMergeReaderExecutor`、`TableRowIDScan` worker、`resultCh` | `IndexLookUpExecutor` :40（`IndexAccess` 枚举 :17）、`IndexMergeExecutor` :487 |
| 关键函数 | `buildTableReader` / `buildIndexReader` / `buildIndexLookUpReader`、worker `fetchHandles`/`lookupTableTask` | `IndexLookUpExecutor::open` :141、`IndexMergeExecutor::open` :558、`next` :464/:790、`scan_bounds` :936、`collect_bounds` :1018 |
| 调用链 | `builder → IndexLookUp/IndexMerge → DistSQL Build → worker 并发 → table lookup` | `builder → IndexLookUpExecutor / IndexMergeExecutor → open() 全量扫描/回表 → rows Vec → next() 一次返回` |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 数据结构 | 索引扫 + 回表 probe 的流水线（Build/Probe 两级 worker + 结果 channel） | `open()` 内同步完成：索引 key 扫描 → handle 收集 → 回表 → `self.rows: Vec<Vec<Datum>>` 全量物化 | S2 | 见 §3；`next()` :464/:790 将 `self.rows` 一次性 `drain` 到单 Chunk |
| 主流程 | 并发 worker，流式产出；`LIMIT` 早停 | 单线程同步；`LIMIT` 通过 `index_fetch_limit` 在 Build 阶段截断（注释 :54-56），但 Probe 仍全量回表到 Vec | S2 | 无 goroutine/线程池对应（文件头 :4 自述“not this feature: lookup push-down, parallel workers”） |
| IndexMerge | OR/AND 两族（union / intersection） | 仅 OR union 路径；文件头明示 `IndexMerge intersection` 不在本实现；Intersection 由 planner 侧表达（解析见 `builder.rs`） | S2 | 与 TiDB `IndexMergeReaderExecutor` 覆盖不全 |
| 错误分支 | 错误码详尽 | `ERR_NO_DB`/`ERR_NO_SUCH_TABLE`/`unsupported` | S1 | — |
| 边界语义 | 覆盖索引、PAD SPACE 排序键还原、表达式索引 | 覆盖索引若含表达式 key / 损失性 collation key → 自动降级回表（:165-175 注释与逻辑），但**保留 `IndexReader` 计划形状** | S2/S3 风险 | EXPLAIN 与真实读写不一致（见 AU-002 同模式） |
| 算法复杂度 | 并行 O(handles/并发) | 串行 O(handles) + 全量内存驻留 | S2 | — |

### 2.1 关键信号核实（E1）

- :165-175 注释：表达式索引与损失性 collation 键（未存 restored value，与 TiDB 不同）会把 `self.covering = false` 强制回表，但注释明确“The index-only plan shape is kept”——即计划仍渲染为 `IndexReader`（覆盖索引），执行却回表。
- :177-182：DNF 重叠 range 在 `open()` 里 `unique` 去重（“EXPLAIN keeps the duplicate range text; only the executed access list is deduplicated”）——执行输入与展示输入已被刻意分叉。
- `SEALDB_IM_DEBUG` :777：调试打印（P3）。
- `open()` 全量物化（:140-465、:557-790）。

## 3. 性能设计评述（非语言本身）

- **执行模型**：TiDB `IndexLookUpExecutor` 是 Build/Probe 两级 worker 并行的流式模型（每个 task 一个 handle 批次，limit 可提前终止）；SealDB 是 `open()` 内同步全量物化——大表回表会把全部行（含所有列 `Datum`）放进内存。
- **资源与退化风险**：
  - 无并发 worker（头注自述）；
  - 全量 `Vec<Vec<Datum>>` 无背压/无 spill（与 TableReader/Apply 同模式）；
  - 覆盖索引因无 restored value 退化为回表，且 EXPLAIN 不体现（正确性 + 性能双偏差）。
- **算法/数据结构**：`IndexAccess::Range` 支持复合范围/LIKE 前缀/keep order 排序合并（:820-865），范围构建与 planner 共享 `access_range`（合理复用）。
- **实测证据**：待 Phase 4（对比回表次数、耗时、内存峰值、EXPLAIN 与实际访问路径一致性）。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| IndexLookUp/IndexMerge 无并行 worker，`open()` 全量物化到 `Vec<Vec<Datum>>` | `distsql.rs:140-465,557-790`, 文件头 :4 | S2 / D5 | P1 | E1 |
| IndexMerge 仅 OR union，无 intersection（`Completeness wave / not this feature`） | `distsql.rs:1-5` | S2 / D4,D6 | P2 | E1 |
| 表达式索引/损失性 collation 键强制回表但保留覆盖索引 EXPLAIN 形状 | `distsql.rs:165-175` | S2/S3 / D8,D10 | P1 | E1 |
| 执行去重 range 与 EXPLAIN range 文本刻意分叉 | `distsql.rs:177-182` | S2/S3 / D8 | P2 | E1 |
| `SEALDB_IM_DEBUG` 调试打印位于执行路径 | `distsql.rs:777` | S1 / D11 | P3 | E1 |

## 5. 结论

- **模块结论**：`simplified`
- **置信度**：中高（执行模型、去重、覆盖索引降级逻辑与限制注释经 E1 精读）
- **未覆盖分支 / 下一步**：
  1. 核对 `scan_bounds`/`collect_bounds` 与 TiDB IndexMerge 范围/交集处理的边界差异（含 partition/global index）。
  2. Phase 4 做 IndexLookUp 大表回表内存与耗时基线。

## 6. 复核与部分修复（2026-12-30）

- **已修复（部分）**：
  - `IndexLookUpExecutor` 无序 batch-probe 路径（`probe_batched && !common_handle && order_by.is_empty()`）：`open()` 仅扫描索引、排序 `(physical_id, handle)` 列表并存入 `ProbeStream`，`next()` 按 `DISTSQL_CHUNK_ROWS=1024` 分批回表（`txn.get_locked` + `decode_lookup_row`），按 chunk 经 `with_index_dst_double` + `filter_rows` 应用下推过滤并产出 Chunk；不再把全部回表行放进 `Vec<Vec<Datum>>`。
  - `IndexLookUpExecutor` 其余物化路径与 `IndexMergeExecutor`（`open()` 仍全量物化）改为 `next()` 按 1024 行分批 drain 输出 Chunk（移除单次 `emitted` 标记），避免向父算子吐出单个无限大 Chunk。
  - 删除 `SEALDB_IM_DEBUG` 热路径 env 读取与 stderr 调试（`distsql.rs`、`builder.rs`）。
- **验证**：新增 session 单测 `test_index_lookup_streams_probe_rows`（1,500 行回表跨 2 个 chunk，验证完整性与 handle 顺序）；`cargo test --workspace --exclude sealdb-integrationtest`、`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`、`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`python3 project/scripts/audit_gate.py` 均通过。
- **残余（保持 `open`）**：无 Build/Probe 并行 worker；覆盖索引、`keep order`、GLOBAL index `merge_order`、`order_by` 排序与 common-handle 排序路径仍全量物化；IndexMerge 仍全量物化且仅 OR union 无 intersection；表达式索引/损失性 collation 键降级回表但保留 `IndexReader` 计划形状；执行去重 range 与 EXPLAIN 文本刻意分叉。

## 7. 修复记录（2027-01-01，AU-014 部分：IndexMerge intersection 执行）

- `IndexMergeExecutor` 新增 `intersection: bool`，`pkg/executor/builder.rs` 从 `PhysicalPlan::IndexMerge.intersection` 透传。
- 非 clustered-handle 路径：逐 partial path 独立扫描索引（新增 `index_merge_path_access` 统一 `seek`/`ranges` 访问），对每个 arm 应用其 `residual_selection`，然后对所有 arm 的 `(physical_id, handle)` 集合求交，仅对交集行回表；空交集提前终止。
- 含 clustered-handle arm（`table_range`）的 intersection：直接扫描表并按完整语句谓词过滤（该 arm 的精确 handle 集合与更强索引 arm 的交集不变），不再 union 各 arm。
- 交集结果仍经过既有 pushed/probe 过滤与 `order_column`/`limit` 后处理；新增 `session::tests::test_index_merge_intersection_results` 覆盖普通双索引交集、空交集、ORDER BY/LIMIT、clustered-handle arm 交集与附加非索引谓词。
- **残余（保持 `open`）**：仍无并行 worker；有序/带嵌入 limit/`table_range` arm 的 IndexMerge 仍走物化面，普通 union/intersection 已流式回表（见 §8）。

## 8. 修复记录（2027-01-01，AU-014 部分：IndexMerge 流式回表）

- `IndexMergeExecutor` 新增 `MergeProbeStream`：非 `table_range` 的普通 union/intersection 在 `open()` 只收集合并后的 `(physical_id, handle)` 列表，`next()` 按 `DISTSQL_CHUNK_ROWS=1024` 分批回表、逐 batch 应用 `pushed` 与 `probe_selection` 过滤并按 `tidb_mem_quota_query` 计费，不再把全部结果行常驻 `Vec<Vec<Datum>>`。
- 每个 partial path 的 `residual_selection` 仍在收集 handle 阶段按 arm 过滤（union 保留任一 arm 接受的行，intersection 要求所有 arm 接受）；`residual_selection` 提前过滤复用 `decode_lookup_row`，删除手写列解码循环。
- 有序（`order_column`）、带嵌入 `limit` 以及含 clustered-handle `table_range` arm 的合并保留既有物化路径，语义与排序/截断顺序不变；`open()` 每次重置 `rows`/`probe_stream`。
- 新增 `session::tests::test_index_merge_streams_probe_rows`：1,500 行双索引 OR union 跨多个 1,024 行 batch 回表（验证完整集合）以及外层 `ORDER BY … LIMIT` 结果。
- **残余**：仍无 Build/Probe 并行 worker；覆盖索引、`keep order`、GLOBAL index `merge_order`、`order_by` 排序与 common-handle 排序路径仍全量物化；表达式索引/损失性 collation 键降级回表但保留 `IndexReader` 计划形状；执行去重 range 与 EXPLAIN 文本刻意分叉。
