# 审计卡：pkg/executor/cop_client.rs

- **包/层级**：T1 · `sealdb-executor`
- **审计日期**：2026-12-29（2026-12-31 复核修复 AU-012）
- **审计人**：agent（E1 精读，Phase 2 / Wave 2）
- **抽样依据**：文件大小（1,562 行）、manifest=partial、3 处 `SEALDB_*` 环境变量（`SEALDB_USE_COP_RPC` / `SEALDB_USE_BATCH_COP` / `SEALDB_USE_MPP`）
- **关联账本**：AU-012（fixed，ADR-0015）

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/executor/table_reader.go` + `pkg/store/copr/*` + `distsql/*`（DistSQL 客户端、Region 路由、重试、并发 worker） | `pkg/executor/cop_client.rs` + `pkg/store/copr` 侧 tipb 编码/客户端 |
| 行数（非测试） | DistSQL/copr 层数千行 | 约 1,200 行 |
| 关键类型 | `CopTask`、`kv.Request`、`copIterator`、`RegionRequestSender` | `CopTask`、`Selection`、`TipbExpr`、`CmpFamily`、`PushedSelection` |
| 关键函数 | `buildTableScanTask`、`coprocessorWorker`、`CopIterator.Next`、`distsql.Select` | `build_table_cop_tasks`、`encode_pushed_selection`、`try_execute_cop_tasks_remote`、`execute_cop_tasks_locally`、`ensure_remote_mode_supported` |
| 调用链 | `TableReaderExec → distsql → copIterator worker goroutines → TiKV Cop RPC / TiFlash BatchCop / MPP` | `TableReaderExec::open (:331) → ensure_remote_mode_supported → try_execute_cop_tasks_remote`（默认 `Ok(None)`）→ `execute_cop_tasks_locally`（本地 KV 事务扫描） |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 数据结构 | `CopTask` + tipb `DAGRequest`/`Executors` + Region 分片 | `CopTask`（由 `build_table_cop_tasks` 生成）+ tipb `Selection` 编码（`CmpFamily` 映射不同比较函数签名） | S1/S2 | tipb 编码基本同构，仅支持 `Selection` 与请求级 `Limit`（无 Projection/Agg/TopN cop 算子下推） |
| 主流程 | 总是走 DistSQL → TiKV（分布式扫描 + 并发 worker + 重试） | 默认本地 KV 扫描；`SEALDB_USE_COP_RPC=1` 走真实 TiKV Coprocessor RPC；`SEALDB_USE_BATCH_COP`/`SEALDB_USE_MPP` 显式返回 1235 | 已按 ADR-0015 收敛 | 默认单机 KV 是书面认可的执行模型，不再模拟分布式 |
| 远程路径正确性 | Region 分片 + 真实 handle 返回 | `decode_select_rows_with_handles` 从 `SelectResponse.chunks[*].rows_meta[*].handle` 取真实 handle；缺失或数量不匹配直接报错；每个 range 最多 3 次重试并重新解析 Region leader | 已修复 | 删除序号 `i + 1` 伪造 handle |
| 错误分支 | 错误码传播/重试/Backoff | 远程 RPC/解码失败直接返回给客户端；不再 `eprintln!` 后回退本地；JSON 列显式启用 Cop RPC 时返回 1235；BatchCop/MPP 返回 1235 | 已修复 | 本地 KV 仅在未启用远程、或事务 pending/行锁等不适合远程快照时使用 |
| 边界语义 | 远程返回真实行序（key 序） | 远程行按响应顺序，handle 为真实值；`pad_row` 补齐列；mixed encode_type 报错 | 已修复 | 详见 `pkg/store/copr/dag.rs` / `rpc.rs` |
| 算法复杂度 | 并发扫描 O(Regions × 并发度) | 本地单线程遍历全部 range/task；Cop RPC 每 range 顺序发送 | 部分 | DistSQL 并行与 IndexMerge 仍列 backlog（AU-014/030） |

### 2.1 关键信号核实（E1 / 复核）

- 模块头已更新为：默认本地 KV、显式 `SEALDB_USE_COP_RPC` 走真实 RPC、BatchCop/MPP 返回 `ER_NOT_SUPPORTED_YET`。
- 三开关仍由显式环境变量读取（配置参数，非调试开关）；`ensure_remote_mode_supported` 在扫描入口先拒绝 BatchCop/MPP，即使该查询本应走本地路径也会报错。
- 唯一的非测试调用点仍是 `pkg/executor/table_reader.rs:331`；Cop RPC 返回 `Result<Option<_>>`，`Ok(None)` 才落到 `execute_cop_tasks_locally`。
- `remote_table_scan_type_supported` 拒绝 JSON 列，启用 Cop RPC 时返回 1235，不再静默本地扫描。
- 事务有 dirty keys / 行锁 / 非 clustered handle 时保留本地事务扫描以读取 pending overlay；这是正确性路径，不是失败回退。
- `pkg/store/copr` 的 `MppClient`/BatchCop 客户端仍保留并有 live 测试，但执行器不再调用（ADR-0015）。

## 3. 性能设计评述（非语言本身）

- **算法/数据结构**：本地路径仍单线程顺序扫描；Cop RPC 每 range 顺序发送，缺少 TiDB Region 级并发 worker。
- **执行模型**：默认单机 KV（内存或 TiKV 事务 KV）模型；Cop RPC 是显式 opt-in 加速，返回真实 handle 与错误。
- **资源与退化风险**：显式远程模式下错误可观测；MPP/BatchCop 明确拒绝，不再有伪分布式 fallback。DistSQL 并发、Projection/Agg/TopN 下推仍为后续优化。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 | 状态 |
|---|---|---|---|---|---|
| 分布式 Cop/BatchCop/MPP 执行默认关闭（env opt-in），默认本地 KV 扫描 | `cop_client.rs`；`table_reader.rs` | S2 / D6 | P1 | E1 | 已按 ADR-0015 定为单机 KV 默认 + Cop RPC opt-in；BatchCop/MPP 显式拒绝（1235） |
| 远程路径用序号伪造 row handle（`i + 1`） | `cop_client.rs`（旧 `rows_from_select_response`）；`store/copr/dag.rs` | S2 / D6,D9 | P1 | E1 | 已修复：真实 `rows_meta.handle` 解码 + 缺失报错测试 |
| 远程失败静默回退本地（仅 `eprintln!`），无重试/Region 重路由/错误传播 | `cop_client.rs`；`store/copr/rpc.rs` | S2 / D6,D10 | P2 | E1 | 已修复：错误传播；每 range 3 次重试并重新解析 Region leader |
| 远程表扫描不支持 JSON 列（存储格式 canonical JSON 与 TiDB BinaryJSON 不一致） | `cop_client.rs` | S2 / D6,D9 | P2 | E1 | 显式启用 Cop RPC 时返回 1235（不再静默本地） |
| cop 下推支持 Selection 编码 + 请求级 Limit（无 cop Projection/Agg/TopN 算子编码） | `cop_client.rs`（`encode_pushed_selection` / `encode_*_expr` 范围） | S2 / D6 | P2 | E1 | open（优化 backlog） |

## 5. 结论

- **模块结论**：`simplified`（默认单机 KV 执行模型，Cop RPC 显式 opt-in；AU-012 的伪造 handle/静默回退/伪 MPP 风险已按 ADR-0015 修复）
- **置信度**：高（真实 handle 解码、错误传播、重试与显式拒绝分支均经代码与单测确认；真实 TiKV 集群行为仍需 live 环境复核）
- **未覆盖分支 / 下一步**：
  1. 在有本地 TiKV 的环境执行 `SEALDB_USE_COP_RPC=1` 的端到端验证（含 `_tidb_rowid` 与 UPDATE/DELETE 键改写）。
  2. DistSQL 并行 worker、Projection/Agg/TopN 下推与 IndexMerge intersection（AU-014/030 backlog）。
