# 审计卡：`pkg/meta/meta.rs` + `pkg/meta/model/*`

- **包/层级**：T2 · `pkg/meta`
- **审计日期**：2026-12-29
- **审计人**：audit-agent
- **抽样依据**：T2 包级精读（manifest 映射文件：`meta.go` / `model/*.go`）
- **关联账本**：AU-020, AU-032

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/meta/meta.go`（Meta 客户端/事务内 Mutator） | `pkg/meta/meta.rs`（非测试 536 行 / 总 612 行） |
| 行数（非测试） | `pkg/meta/model/*.go` 汇总对照 | `pkg/meta/model/{db,table,column,index,job,partition,key_hash,mod}.rs`（非测试 3,842 行 / 总 3,973 行） |
| 关键类型 | `Mutator`、`DBInfo`、`TableInfo`、`SchemaState`/`JobState` | 同名 Rust 结构（`serde` 模型），`Mutator`、`SchemaState`/`JobState` 枚举 |
| 关键函数 | `GenMetaKey`、`CreateDatabase`、`UpdateTable`、`load` | `meta.rs::Mutator`、`load_encoded`、`TableInfo::locate/prune_partitions` |
| 调用链 | `domain → meta → KV txn → PD allocator` | `domain → sealdb_meta → StepKV`（本文件为内存 `BTreeMap`→KV 快照） |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定（S0–S4） | 说明 |
|---|---|---|---|---|
| 数据结构 | protobuf 编码 + 按 key 前缀分域 | `BTreeMap<Vec<u8>, Vec<u8>>` 内存 Mutator + JSON 编码模型 | S2 | `meta.rs:79-82,327,339`；内部自洽，无跨版本/跨工具兼容 |
| 主流程/控制流 | 增量 `Meta txn`，按 key range 读取 | 全量重载：`load_encoded` 清空后灌入全部 pairs（`meta.rs:295-301`） | S2 | 与 AU-020 同根（单 blob 持久化） |
| 错误分支 | typo/校验错误分类 | 基本对应 | S1 | — |
| 边界语义 | 嵌套子分区/reorg 中间态完整建模 | 注释自述缺口（`partition.rs:117`） | S2 | `Completeness wave: nested subpartition storage, reorg states` |
| 算法复杂度 | `pkg/planner/core` + `pkg/util/ranger` 负责裁剪 | 分区裁剪在 model 层（`partition.rs` 非测试 2,460 行 / 总 2,513 行）：`PartitionInfo::locate/prune`（:211,:379）、`TableInfo::locate_partition(_row)/prune_partitions`（:1115,:1123,:1160） | S1 | `rule_partition_processor.rs:128` 仅薄包装；meta 反向依赖 `sealdb_parser`/`sealdb_types`/`sealdb_util`（D2，AU-032） |

## 3. 性能设计评述（非语言本身）

- 算法 / 数据结构差异：元数据变更先入内存 `BTreeMap`；2026-12-31 起 `persist_meta` 通过 `Mutator.pending_changes()` 只写与持久化基线不同的键值（ADR-0020），但每次仍对内存键做 O(键数) 比较，读取 `load_encoded` 仍为全量复制、无按 key range 的增量加载。
- 执行模型差异：DDL 元数据提交与 domain 同步执行共用单锁路径（AU-020），无异步 job 状态推进。
- 资源与退化风险：删除键与差量写入已避免全量 KV 重写，但全量重载与单进程安装/文件锁仍在；`partition.rs` 位于 model 层导致依赖倒置与层间耦合。
- 实测证据：Phase 4 未单独压测 meta；DDL 行为依据 E1 静态证据 + 回归套件。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| 元数据全量重写/单 blob 持久化（与 DDL 同步执行同根） | `meta.rs:79-82,295-301,327,339`；`domain/domain.rs` | S2 / D10 | P1（AU-020） | E1（2026-12-31 `persist_meta` 已改为差量键写入，见 §6 / ADR-0020；单 blob 全量加载/文件锁仍在） |
| 分区裁剪逻辑置于 model 层，依赖方向倒置 | `model/partition.rs:211,379,1115,1123,1160`；`rule_partition_processor.rs:128` | S1 / D2 | P1（AU-032） | E1 |
| 子分区存储/reorg 中间态未建模 | `model/partition.rs:117` | S2 / D12 | P2 | E0+E1 |

## 5. 结论

- **模块结论**：`simplified`（模型与 key/allocator 封装基本对齐，存储语义为单 blob 简化；分区裁剪逻辑被放进 model 层）。
- **置信度**：高（读取 `meta.rs:1-160,295-330` 与 `model/{key_hash,job,table,partition}.rs` 头/函数清单；行数与依赖通过 `wc -l`/`rg` 复核）。
- **未覆盖分支 / 下一步**：allocator 分区相关函数、`TableInfo` 全量校验路径待后续逐函数对照；`model/partition.rs` 语义正确性（S1 判定）仍需单独对拍用例佐证。
- **审核记录**：2026-12-29 建卡；2026-12-29 规范化模板并修正行数口径（非测试 536 / 3,842 行，总 612 / 3,973 行）。

## 6. 修复记录（2026-12-31，ADR-0020 / AU-020 部分）

- **元数据增量持久化**：`Mutator` 新增持久化基线 `persisted: BTreeMap`，`load_encoded` 建立基线；新增 `pending_changes()` 计算删除键与值差异 puts，新增 `commit_changes()` 仅在 KV 事务提交成功后推进基线并清理删除标记；`Domain::persist_meta` 只对差量键执行 `set`/`delete`，不再遍历全量 `encoded_pairs()` 重写。提交失败时基线保持不变，下次持久化可重试同一差量。
- **测试**：`pkg/meta` 新增 `test_pending_changes_only_include_deltas`（空差量、单键修改、提交清空、删除差量）；`sealdb-meta --lib` 12/12、`sealdb-domain --lib` 11/11 通过。
- **残余**：`load_encoded` 仍全量载入、`persist_meta` 仍受跨进程临时文件锁保护，DDL 同步单写者/异步 job state 与 `model/partition.rs` 层间耦合仍 open（AU-020/032）。
