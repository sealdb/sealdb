# 审计卡：pkg/executor/cop_client.rs

- **包/层级**：T1 · `sealdb-executor`
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读，Phase 2 / Wave 2）
- **抽样依据**：文件大小（1,562 行）、manifest=partial、3 处 `SEALDB_*` 环境变量（`SEALDB_USE_COP_RPC` / `SEALDB_USE_BATCH_COP` / `SEALDB_USE_MPP`）
- **关联账本**：AU-012

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/executor/table_reader.go` + `pkg/store/copr/*` + `distsql/*`（DistSQL 客户端、Region 路由、重试、并发 worker） | `pkg/executor/cop_client.rs`（1,562 行）+ `pkg/store/copr` 侧 tipb 编码/客户端 |
| 行数（非测试） | DistSQL/copr 层数千行 | 1,562 行 |
| 关键类型 | `CopTask`、`kv.Request`、`copIterator`、`RegionRequestSender` | `CopTask`、`Selection`、`TipbExpr`、`CmpFamily`、`PushedSelection` |
| 关键函数 | `buildTableScanTask`、`coprocessorWorker`、`CopIterator.Next`、`distsql.Select` | `build_table_cop_tasks` :900+、`encode_pushed_selection`、`try_execute_cop_tasks_remote` :1110、`try_mpp_or_batch` :1038、`execute_cop_tasks_locally` :930+ |
| 调用链 | `TableReaderExec → distsql → copIterator worker goroutines → TiKV Cop RPC / TiFlash BatchCop / MPP` | `TableReaderExec::open (:331) → try_execute_cop_tasks_remote`（默认短路为 None）→ `execute_cop_tasks_locally`（本地 KV 事务扫描） |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 数据结构 | `CopTask` + tipb `DAGRequest`/`Executors` + Region 分片 | `CopTask`（由 `build_table_cop_tasks` 生成）+ tipb `Selection` 编码（`CmpFamily` 映射不同比较函数签名 :61-90） | S1/S2 | tipb 编码基本同构，但仅支持 `Selection` 与请求级 `Limit`（无 Projection/Agg/TopN cop 算子下推） |
| 主流程 | 总是走 DistSQL → TiKV（分布式扫描 + 并发 worker + 重试） | **默认本地 KV 扫描**（`execute_cop_tasks_locally`）；仅当 `SEALDB_USE_COP_RPC` / `SEALDB_USE_BATCH_COP` / `SEALDB_USE_MPP` 置位时才尝试远程 :1110-1160 | **S2/S4 风险** | 见 AU-012 |
| 远程路径正确性 | Region 分片 + 真实 handle 返回 | `rows_from_select_response` :1012 用**序号 `i + 1` 伪造 row handle**（`handle: (i as i64) + 1`）；MPP gather 并发硬编码 `1`（:1054）；失败仅 `eprintln!` 并回退本地 | **S2（正确性风险）** | 远程行无真实 handle，若下游依赖 `_tidb_rowid`/覆盖索引 handle 语义会偏差；无重试/Region 重路由 |
| 错误分支 | 错误码传播/重试/Backoff | 远程失败打印并 `return None` 回退本地扫描（:1088, :1096, :1132），错误被吞掉 | S2 | 调试期友好但隐藏分布式错误 |
| 边界语义 | 远程返回真实行序（key 序） | 远程行按响应顺序编号 handle，并依赖 `pad_row` 补齐列 | S2 | 见上 |
| 算法复杂度 | 并发扫描 O(Regions × 并发度) | 本地单线程遍历全部 range/task：`for task { for range { txn.scan(...) } }`（:970-975） | S2 | 无并发 worker |

### 2.1 关键信号核实（E1）

- 模块头注释直接声明：“optionally consume TiKV Coprocessor / BatchCop / MPP rows **when `SEALDB_USE_COP_RPC` / `SEALDB_USE_BATCH_COP` / `SEALDB_USE_MPP` is set**”（:1-4）。三开关均由 `env_flag` 读取（:980-999，默认 false）。
- 唯一的非测试调用点是 `pkg/executor/table_reader.rs:331`，且返回 `None` 后立即回退 `execute_cop_tasks_locally`。
- `remote_table_scan_type_supported` :1079-1108：JSON 类型不支持远程 decode（注释：SealDB 存储的 canonical JSON 文本与 TiDB BinaryJSON 不一致）。
- 本地执行路径在表行上先 `decode_scanned_rows` 再 `cop_pushable` 过滤（见 `execute_cop_tasks_locally` 与 `TableReaderExec::open` 的 `filter_rows`），即 cop 下推条件最终在 SealDB 进程内用 `sealdb_expression` 重新求值——与“下推”在 TiKV 上执行不是同一代价模型。

## 3. 性能设计评述（非语言本身）

- **算法/数据结构**：TiDB 的 TableReader 依赖 Region 级并行 cop worker + 重试；SealDB 默认本地单线程 KV scan（单事务内顺序 `scan`），在分布式/大表扫描上无并发、无 Region 切分并行。
- **执行模型**：本地路径是“单机兜底”模型——cop DAG 用来携带 Selection（及请求级 Limit），实际计算在本地求值；`TableReaderExec::open` 还会把结果全量物化进 `Vec<Vec<Datum>>`（见 executor 整体发现）。
- **资源与退化风险**：远程路径失败静默回退 + 伪造 handle，可能掩盖分布式语义问题；远程路径不支持 JSON 列；MPP gather 并发度 1。
- **实测证据**：待 Phase 4（对比 `EXPLAIN` DAG、Cop 调用数与扫描耗时）。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| 分布式 Cop/BatchCop/MPP 执行默认关闭（env opt-in），默认单机本地 KV 扫描替代分布式路径 | `cop_client.rs:1-4,980-999,1110-1160`；`table_reader.rs:331` | S2/S4 / D6 | P1 | E1 |
| 远程路径用序号伪造 row handle（`i + 1`），非 TiKV 真实 handle | `cop_client.rs:1012-1036` | S2 / D6,D9 | P1 | E1 |
| 远程失败静默回退本地（仅 `eprintln!`），无重试/Region 重路由/错误传播 | `cop_client.rs:1088,1096,1132`, `try_execute_cop_tasks_remote` | S2 / D6,D10 | P2 | E1 |
| 远程表扫描不支持 JSON 列（存储格式 canonical JSON 与 TiDB BinaryJSON 不一致） | `cop_client.rs:1079-1108`（注释） | S2 / D6,D9 | P2 | E1 |
| cop 下推支持 Selection 编码 + 请求级 Limit（无 cop Projection/Agg/TopN 算子编码） | `cop_client.rs`（`encode_pushed_selection` / `encode_*_expr` 范围） | S2 / D6 | P2 | E1 |

## 5. 结论

- **模块结论**：`simplified`（分布式路径为 opt-in 且不完整，默认本地兜底；建议在最终报告中按 S4 风险单列）
- **置信度**：中高（路由/开关/回退逻辑、远程 handle 伪造、编码覆盖面均经 E1 精读；`sealdb_store` 侧 MPP/BatchCop 客户端实现细节未在本卡范围）
- **未覆盖分支 / 下一步**：
  1. 精读 `sealdb_store` 的 `execute_cop_task_blocking` / `MppClient` / `build_table_scan_tasks`，核对 Region 路由与分片是否真实。
  2. Phase 4 实测 `SEALDB_USE_COP_RPC=1` 在 TiKV 集群下的正确性（尤其 `_tidb_rowid` 语义）。
