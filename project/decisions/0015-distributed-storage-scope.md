# ADR-0015: 分布式存储接入范围（单机 KV 默认、Cop RPC 显式启用、BatchCop/MPP 显式拒绝）

- 状态：**accepted**
- 日期：2026-12-31
- 关联：AU-012；requirements C4；architecture §5；risks R3

## 背景

审计发现 AU-012：`pkg/executor/cop_client.rs` 的远程 Cop/BatchCop/MPP 分支由环境变量
`SEALDB_USE_COP_RPC`/`SEALDB_USE_BATCH_COP`/`SEALDB_USE_MPP` 开启，但：

- 远程行按序号 `i + 1` 伪造 row handle，`_tidb_rowid` 与 UPDATE/DELETE 键改写可能落到
  错误的行；
- RPC/decode 失败只 `eprintln!` 并回退本地扫描，隐藏分布式错误；
- Region 失败无重试/重定位；
- MPP/BatchCop 分支实际是实验性客户端串联，并非经过验证的完整 MPP 执行，继续暴露
  环境变量入口会构成“局部 S4 模拟分布式”；
- 默认本地 KV 扫描是 SealDB 当前真正可靠的执行模型，但没有书面 ADR 界定范围。

## 决策

1. **默认可执行模型**：TableReader 默认通过本地 KV 事务扫描执行 tipb CopTask（内存存储
   读内存版本链；`--store tikv` 经 `TxnHandle` 读 TiKV 事务）。这是 SealDB v1 的真实单机
   执行路径，不再对外宣称默认走 TiDB 分布式 Cop 执行。
2. **Cop RPC 显式 opt-in**：仅当 `SEALDB_USE_COP_RPC=1` 且事务无未提交写入、无行锁、
   表使用 clustered handle 时，才经 `pkg/store/copr` 的 `/tikvpb.Tikv/Coprocessor` RPC
   执行真实 Region 路由的 tipb TableScan DAG：
   - row handle 必须取自 `SelectResponse.chunks[*].rows_meta[*].handle`；元数据缺失或
     行数不匹配直接返回解码错误，不再按序号猜测；
   - 每个 range 最多尝试 3 次并重新解析 PD Region leader；
   - RPC/解码失败直接传播给客户端，不再静默回退本地；
   - JSON 列等尚未保证字节级兼容的列类型在显式启用 Cop RPC 时返回
     `ER_NOT_SUPPORTED_YET`（1235），而不是悄悄换成本地扫描；
   - 因存在未提交写入/行锁/非 clustered 表而不适合远程快照的事务，仍由本地事务扫描
     读取 pending overlay（这是正确性所需路径，不是失败回退）。
3. **BatchCop / MPP 显式拒绝**：设置 `SEALDB_USE_BATCH_COP` 或 `SEALDB_USE_MPP` 时，
   执行器返回 `ER_NOT_SUPPORTED_YET`（1235），错误信息指明对应开关；不再模拟
   BatchCop/MPP gather。`pkg/store/copr` 中的 `MppClient`/BatchCop 客户端保留为未来接入
   的基础与 live 测试对象，但不再从执行器路径可达。
4. **下推面边界**：Executor 仅向 TiKV 下推 tipb `Selection` 与请求级 `Limit`；Projection/
   Agg/TopN 下推属于性能优化 backlog，不阻塞本 ADR 的“去伪造/显式拒绝”目标。

## 后果

### 正面

- 消除伪造 row handle、静默失败回退和 MPP/BatchCop 伪模拟三项正确性/诚实性风险。
- 默认单机 KV 与显式 Cop RPC 的边界有书面约定，集成测试默认不依赖外部 TiKV。
- 远程 cop 错误可观测，Region leader 变化具备重试恢复能力。

### 负面 / 代价

- 默认执行仍是单机顺序扫描，不提供 TiDB DistSQL 的 Region 并发下推收益；Cop RPC 仅
  作为显式 opt-in（AU-014/030 的 DistSQL 并行仍在 backlog）。
- 启用 Cop RPC 后遇到 JSON 列会直接报错，用户需关闭该开关走本地扫描。
- 完整 MPP/跨节点聚合、BatchCop 调度与 TiFlash 执行仍是后续功能，不在 v1 范围内。

## 备选方案

| 方案 | 结论 |
|---|---|
| 继续保留 MPP/BatchCop 实验路径并静默回退 | 拒绝：无法验证 MPP 语义，且会继续掩盖错误 |
| 一次性实现完整 DistSQL/MPP | 暂缓：工程量数周且依赖 TiFlash 环境，先用最小真实 Cop RPC + 显式拒绝收敛风险 |
| 删除 `pkg/store/copr` 客户端 | 拒绝：live TiKV smoke 与未来接入需要保留，且已有单元测试覆盖 |

## 验证方式

- `cargo test -p sealdb-store --lib copr`：包含 `decode_select_rows_with_handles` 的真实
  handle 映射与缺失元数据报错测试。
- `cargo test -p sealdb-executor --lib cop_client::tests`：远程模式/类型白名单测试。
- `cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all -- --check`、
  `python3 project/scripts/audit_gate.py`。
- `./tests/integrationtest/run-tests.sh -s memory` 255/255 回归。
- 有本地 TiKV 时可选执行 `SEALDB_USE_COP_RPC=1` 的 cop 测试验证真实 RPC 路径。

## 参考

- `pkg/executor/cop_client.rs`、`pkg/executor/table_reader.rs`
- `pkg/store/copr/{dag,rpc,task,mpp}.rs`
- `project/audit/cards/executor/cop_client.md`、`project/audit/ledger.md` AU-012
