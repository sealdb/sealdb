# 审计卡：pkg/executor/join/hash_join_v1.rs

- **包/层级**：T1 · `sealdb-executor`（join 子包）
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读，Phase 2 补全覆盖）
- **抽样依据**：>1000 生产行（1,808 行）；文件头完备性自述；`SEALDB_DBG_JOIN`、NOT IN 哨兵
- **关联账本**：AU-004, AU-030

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/executor/join/hashjoinprobe.go`、`hashjoinbuild.go`、`joiner.go`、`pkg/executor/join/v2/*` | `pkg/executor/join/hash_join_v1.rs`（1,929 行含测试）+ `hash_join_spill.rs`（1,019 字节）+ `naaj.rs` |
| 关键类型 | `HashJoinExec`（v1/v2）、Build/Probe worker、`joinChunk`、`HashJoinCtx` | `HashJoinV1Exec { join, left, right, schema, rows: Vec<Vec<Datum>>, mem_limit, spilled, emitted, hidden_using, coalesce_using, build_left, merge_join }` |
| 关键函数 | `Next`/`buildHashJoin`、`probeOuterJoin`、`probeSemiJoin`、`probeAntiJoin`、`probeLeftOuterSemiJoin`、`probeAntiSemiJoin`、`probeLeftOuterAntiSemiJoin` | `open`（:98）、`probe_join`（:370）、`probe_semi`（:469）、`probe_anti`（:691）、`probe_anti_not_in`（:570）、`probe_cross`（:779）、`validate_using_cols`（:825）、`coalesce_using_schema`（:839）、`join_on_is_equijoin`（:949）、`split_on_conditions`（:979） |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 支持范围 | Inner/Left/Right/Semi/Anti/AntiSemi/LeftOuterSemi/LeftOuterAntiSemi/Cross，等值+非等值 ON，USING/NATURAL，Merge/Index/NestedLoop Join | 文件头 :1-6 自述：“Completeness wave / not this feature: **full outer, USING/NATURAL, recursive spill/parallel workers, merge/index join, non-equality ON**. CROSS JOIN materializes both sides in memory (no join-key partition spill).” 实际代码含 USING 合并与隐藏列逻辑（:123-190）——注释与代码部分不一致，需按用例核 | **S2** / D5,D8 | 纯 HashJoin 实现，无 MergeJoin/IndexJoin/NLU 执行器；RIGHT OUTER 有部分支持 |
| 执行模型 | chunk 流式 Build+Probe，并行 worker 池，超过内存阈值多轮分区落盘（`spillMode`），`tidb_hash_join_concurrency` 控制 | `open()` 用 `collect_rows(self.left/right)` **两侧全量物化**到 `Vec<Vec<Datum>>`（:154-155），`probe_*` 在内存中完成，`emitted = true` 一次性产出 | **S2** / D5,D7 | 内存占用 O(两表行数)；所谓 spill（`partition_count`/`partition_rows`）仅单层分区，文件头自述无递归多轮 |
| Build/Probe 侧选择 | 依据代价/`chooseBuildSide` 与统计；build 侧可切换 | `with_build_left(Option<bool>)` 由 planner 估计决定；**执行器竟为 `MergeJoin` 计划服务**：`with_merge_join(bool)` 使 HashJoin 输出按 MergeJoin 预期重排（:41-44, :65-71） | **S2/S3 倾向** / D8 | 执行算子替代计划声称的算子（`merge_join` 标志影响行顺序以对齐 EXPLAIN/输出），与 AU-013 同类“计划-执行语义不一致” |
| USING/NATURAL | 语义在 planner/executor 统一处理 | `coalesce_using`（:31-33）默认 true；隐藏列名用 `\u{1}` 前缀（:182 `format!("\u{1}{qual}")`） smuggled 进 schema | S2 / D1 | 以控制字符前缀区分隐藏列，下游需识别 |
| NOT IN 三值语义 | planner 转 AntiSemi/Null-aware Anti Join，ON 含 `NOT IN` 标记由表达式实现 | `contains_not_in_marker`/`strip_not_in_marker`/`is_not_in_marker`（:518-560）在 executor 中识别 `HashJoin.on` 里的 `__NOT_IN__` 哨兵并走 `probe_anti_not_in`（:570） | **S2/S3** / D8 | AU-004 的运行时消费端：执行语义取决于 `on` 字段中的字符串哨兵 |
| 调试开关 | — | `SEALDB_DBG_JOIN` :479 | S1 / D11 | P3 |

### 2.1 关键信号核实（E1）

- 文件头 :3-6 完备性声明（原文见上）。
- `open()` :98-225：两侧 `collect_rows`、隐藏列 `\u{1}` 前缀、NOT IN 哨兵分支、非等值 ON 走笛卡尔积（`probe_cross`/`probe_cross_tracked`）、`merge_join` 传入交叉探测。
- `hash_join_pairs` 同时供 `update.rs`/`delete.rs` 使用（:8 in each）——行配对算法与 DML 复用。

## 3. 性能设计评述（非语言本身）

- **全量物化**：`open()` 读取左右全部输入到内存 `Vec`，无 chunk 流水线、无早停（如 Semi/Anti 命中即短路）；内存峰值 = 左+右全表。`mem_limit`/spill 仅单层分区（注释）。
- **复杂度**：等值路径哈希 O(n+m)，但非等值 ON 退化为 O(n×m) 笛卡尔积后过滤 `probe_cross`/`probe_outer_non_equi`（TiDB 用 NestedLoop/IndexJoin 时选择更优 join 算法）。
- **单线程**：无 worker 池；`Open` 期间无并发。
- **与计划脱节**：`merge_join` 输出重排、`build_left` 形状，说明 EXPLAIN 计划形状可能由不同执行路径产出。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| HashJoin 仅内存全量物化，无 chunk 流式/并行 worker/多轮递归 spill | `hash_join_v1.rs:1-6,98-158` | S2 / D5,D7 | P1 | E1（AU-030） |
| 不支持 full outer、merge/index join、非等值 ON（退化为笛卡尔积 O(n×m)） | `hash_join_v1.rs:3-6,197-230` | S2 / D5 | P1 | E1 |
| HashJoin 执行器通过 `merge_join` 标志模拟 MergeJoin 计划输出 | `hash_join_v1.rs:41-44,65-71,217-218` | S2/S3 / D8 | P2 | E1 |
| NOT IN 三值语义由 `HashJoin.on` 哨兵驱动（`contains_not_in_marker`/`strip_not_in_marker`） | `hash_join_v1.rs:518-560,164-180` | S2/S3 / D1,D8 | P2 | E1 |
| 隐藏 USING 列以 `\u{1}` 控制字符前缀塞入 schema | `hash_join_v1.rs:123-190` | S2 / D1 | P3 | E1 |
| `SEALDB_DBG_JOIN` 调试 env | `hash_join_v1.rs:479` | S1 / D11 | P3 | E1 |

## 5. 结论

- **模块结论**：`simplified`
- **置信度**：高（文件头自述 + `open`/哨兵/物化 E1）
- **未覆盖分支 / 下一步**：核实 `hash_join_spill.rs` 实际触发条件与 `mem_limit` 行为；量化 N 行表 HashJoin 内存峰值（Phase 4）。

## 6. 复核更新（2026-12-30，AU-030 部分修复）

- **执行模型**：等值 Inner/Left/Right/Semi/Anti 与 `NOT IN` anti（`HashJoin.on` 含哨兵）路径不再在 `open()` 用 `collect_rows` 读入两侧全部行。`open()` 仅物化 build 侧（一次建哈希索引 `build_index`/`matched_build`），probe 侧子执行器移入 `JoinStream.probe`，`next()` 每次拉取一个 probe chunk 并输出对应结果 chunk；`OuterProbe` 对未匹配 probe 行即时补 NULL，`OuterBuildPreserved`（LEFT JOIN 保留左建表 / RIGHT JOIN 保留右建表）在 probe 耗尽后输出未匹配 build 尾块；USING coalesce 列投影在 `open()` 预计算为索引表（`using_project_indices`），逐行应用。
- **保留的物化回退**：`CROSS JOIN` / 非等值 ON（`probe_cross_tracked`、`probe_outer_non_equi`、`probe_semi_anti_non_equi`）、外连接 `build_left=None`（需要两侧行数比较以对齐 TiDB build 方向与行序）以及 build 侧行数超过 `mem_limit` 的 spill 回退（`spilled_join` 单轮 16 分区）。
- **清理**：删除 `probe_semi` 的 `SEALDB_DBG_JOIN` 热路径 env 读取与 stderr 调试；删除不再使用的 `probe_anti_not_in`（流式 `StreamKind::AntiNotIn` 复用 `eval_not_in_pair`）。
- **测试**：新增 `test_stream_probe_emits_one_chunk_per_probe_chunk`、`test_stream_left_outer_preserved_build_and_tail`、`test_stream_right_outer_null_pads_probe`、`test_stream_semi_and_anti_match_materialized`（`ChunkedExec` 固定大小 chunk 验证 chunk 边界/尾块/行序）。`cargo fmt`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --exclude sealdb-integrationtest` 与 `./tests/integrationtest/run-tests.sh -s memory`（`PASS: memory=255 tikv=0 skipped=0`）通过。
- **仍为 open 的残余**：并行 probe worker / full outer / 独立 Merge/Index/NL Join 执行器 / 非等值 ON 的 O(n×m)；`with_merge_join` 仍以 HashJoin 模拟 MergeJoin 输出形状；`\u{1}` 隐藏 USING 列仍待计划层/执行层边界重构处理。

### 修复记录（2026-12-30，ADR-0014 第二批 a）

- `HashJoinV1Exec` 新增 `not_in: bool`（`with_not_in`），`open()` 的 `AntiNotIn` 分流由结构化标志驱动；删除 `is_not_in_marker`/`contains_not_in_marker`/`strip_not_in_marker`/`keep_marker`。`__NOT_IN__` 哨兵不再存在于执行侧。
- 仍 open：`with_merge_join` 形状模拟、`\u{1}` 隐藏 USING 列、并行 probe/full outer/独立 Join 执行器。

## 7. 修复记录（2027-01-01，AU-030 部分：HashJoin 多轮递归 spill）

- `hash_join_v1.rs`：`spilled_join` 委托新增的 `join_spilled_partition`，按 join key 对双方逐轮再分区（`MAX_HASH_JOIN_SPILL_ROUNDS=4`，与 HashAgg spill 上限一致）；每轮读取分区后若只落在一个非空分区（无进展）或达到轮次上限，直接回落 `probe_join`，避免无效递归；空侧分区不再与另一侧配对递归，直接产出保留侧未匹配行（外连接正确补 NULL）；分区读取与递归均在内存上限约束外完成，`mem_limit` 仍用于判定是否继续分区。
- 新增单测 `test_hash_join_recursive_spill_with_duplicates`：40×40 行、5 个重复键、`mem_limit=5` 下多轮 spill 输出与内存 HashJoin 多重集一致（320 行）；既有 `test_hash_join_spill_matches_in_memory` 与外连接 spill 测试通过。
- **仍为 open 的残余**：并行 probe worker、full outer、独立 Merge/Index/NL Join 执行器、非等值 ON 的 O(n×m)、`with_merge_join` 形状模拟与 `\u{1}` 隐藏 USING 列。
