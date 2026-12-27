# ADR-0004: TiKV 客户端策略（tikv-client 优先，kvproto 兜底）

- 状态：**accepted**（2026-11-01 书面 spike：先用 tikv-client 0.4.x，缺 Cop/批量锁再兜底 kvproto）
- 日期：2026-10-19
- 关联：requirements C4；architecture §5；risks R3

## 背景

TiDB 通过 Go 的 `client-go` 访问 PD/TiKV，包含：

- PD：TSO、Region 元数据、调度、etcd（Schema 版本/选主）；
- TiKV：KV RPC、PessimisticLock、Prewrite/Commit、Coprocessor DAG、BatchCop/MPP。

Rust 侧可选：

1. `tikv-client`（client-rust，当前 0.4.x）：高层事务/原始 KV、RegionCache、PD TSO；`RawClient::coprocessor` 可发自定义 Cop 请求。
2. `kvproto` + gRPC（tonic/grpcio）：直接使用 protobuf，控制力最强，但需自研 RegionCache/重试/2PC。
3. 其它第三方客户端：成熟度/维护性不确定。

## 决策（建议）

**首选 `tikv-client 0.4.x`，封装在 `pkg/store/driver` 后；若关键能力缺失，再用 `kvproto + tonic` 实现最小客户端兜底。**

关键能力清单（Phase 0 必须逐项验证）：

| 能力 | 用途 | 验证方式 |
|---|---|---|
| `TransactionClient::new`（PD endpoints） | 建立连接 | 连接本地 PD |
| `begin_optimistic` / `begin_pessimistic` | 事务 | 读写/提交 |
| `get`/`put`/`delete`/`scan`/`batch_get` | KV | 基本读写 |
| `get_for_update` | 悲观锁 / `FOR UPDATE` | 两事务冲突 |
| `commit` / `rollback` | 2PC | 提交后可见/回滚不可见 |
| `current_timestamp` / PD TSO | 时间戳 | 单调递增 |
| RegionCache | 路由 | 写入后 LocateKey |
| `RawClient::coprocessor` | DAG 下推 | 发一个 Selection DAG |
| TLS / API v2 / Keyspace | 生产连接 | 配置项/握手 |
| 批量锁/`lock_keys` | DML 加锁 | 若缺失，记录降级方案 |
| 错误类型映射 | 冲突/Region 错误 | 映射到 `pkg/kv` 错误 |

## 后果

### 正面

- 复用成熟客户端，快速打通事务/路由/TSO。
- Rust 生态内维护，避免 FFI/Go 运行时。
- `pkg/store/driver` 隔离后，未来可替换。

### 负面 / 代价

- `tikv-client` 可能缺少 Coprocessor 高层 API、PessimisticLock 批量、Async Commit/1PC、Keyspace 等；需要适配或兜底。
- 其错误类型/重试语义与 client-go 不完全一致，需要映射。
- 版本升级可能引入 API 变化。

## 备选方案

| 方案 | 结论 |
|---|---|
| 纯 `kvproto` + tonic | 控制力强但工程量大；作为兜底 |
| FFI 调 Go client-go | 引入 Go 运行时/构建复杂度，拒绝 |
| 自己实现 2PC/RegionCache | 重复造轮子，风险高；仅兜底 |

## Phase 0 Spike 交付

- [x] `tools/spikes/tikv-client/` 全清单（TSO + 乐观/悲观事务 + Snapshot + 错误映射 + Raw 表面）。
- [x] 能力矩阵（API 审阅 + 实集群勾选）。
- [x] 失败/缺失项兜底：Cop DAG、批量 pessimistic lock、Keyspace/TLS → `kvproto + tonic` 最小客户端，藏在 `pkg/store/driver`。
- [x] 结论：继续首选 `tikv-client 0.4.x`；Planner/Executor 禁止直接依赖客户端类型。

### 能力矩阵（2026-11-01 审阅 / 2026-12-28 实集群验证）

实集群：本地 PD `127.0.0.1:2379` + TiKV `127.0.0.1:20160`（v8.5.0），`PD_ENDPOINTS=127.0.0.1:2379 cargo run --manifest-path tools/spikes/tikv-client/Cargo.toml` 全部通过。

| 能力 | 结论 |
|---|---|
| `TransactionClient::new` / `current_timestamp` | 实集群 PASS；TSO 单调递增 |
| `begin_optimistic` + get/put/commit | 实集群 PASS |
| `Snapshot` get at commit_ts | 实集群 PASS |
| `begin_pessimistic` / `get_for_update` / put / commit | 实集群 PASS |
| 悲观锁冲突错误映射 | `Error::PessimisticLockError { inner: ResolveLockError([LockInfo]), .. }`（`wait_timeout=0` 不阻塞） |
| 乐观写冲突错误映射 | `Error::MultipleKeyErrors([KeyError(KeyError { conflict: Some(WriteConflict { reason: Optimistic }), .. })])` |
| Region epoch 错误映射 | `Error::RegionError(Box<ProtoRegionError>)`；单 Region 集群未触发 |
| 批量锁 / `lock_keys` | `Transaction::lock_keys` 暴露（乐观入 buffer、悲观走 pessimistic_lock）；实际批量 DML 锁仍由 `pkg/store/driver` 封装 |
| `RawClient::coprocessor` | 实集群仅返回 `Coprocessor plugin is disabled!`：是 RawCoprocessor 插件 RPC，**不是** tipb DAG；DAG 走 `kvproto + tonic`（`pkg/store/copr`） |
| TLS / API v2 / Keyspace | `Config::with_security` / `with_keyspace` 可构造；本地集群未启用 TLS/API v2，未做实连接验证 |

## 验证方式

- 本地 PD/TiKV（优先 8.5.x）跑通 demo。
- 失败项在 `progress.md` 记录，并在 ADR 更新。
- Phase 5/6 的实际事务/Cop 测试作为最终验证。

## 参考

- `tikv-client` 0.4.0 docs（TransactionClient/RawClient/RegionCache）
- `pkg/store/driver/tikv_driver.go`
- `pkg/kv/kv.go`
