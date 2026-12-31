# 审计卡：pkg/domain/domain.rs

- **包/层级**：T1 · `sealdb-domain`（`pkg/domain` 共 4 文件 1,905 行）
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读）
- **抽样依据**：Wave 3 队列；元数据/DDL/统计持久化与锁的核心
- **关联账本**：AU-020, AU-022

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/domain/domain.go`、`pkg/ddl/ddl.go`、`pkg/meta/meta.go`、`pkg/infoschema/infoschema.go` | `pkg/domain/domain.rs`（1,741 行）+ `mdl.rs`/`schema_checker.rs`/`lib.rs` |
| 关键类型 | `Domain`、`InfoSchema`、`DDL`/`Job`、`Meta` | `Domain { inner: RwLock<Inner>, storage, privilege, stats, bind_handle, plan_cache, global_vars, mdl, next_session_id, schema_lease, shutdown_requested, connections, table_locks, shard_allocs, resource_groups, ... }`（2026-12-31 起由 `Mutex<Inner>` 拆分为读写锁，见 §8） |
| 关键函数 | `Domain.InfoSchema`、`DDL.Start`、`meta.NewMutator` | `Domain::execute_ddl`（:1201）、`Domain::infoschema`（:933）、`Domain::reload_schema_from_storage`（:629）、`persist_meta`（:1537）、`load_meta`（:1508）、`meta_file_lock_at`（:1573）、`persist_stats`（:846） |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| DDL 执行模型 | 异步 job 队列：DDL owner 选举 → 写 `mysql.tidb_ddl_jobs` → 分 state（none/delete-reorg/write-reorg/delete-only/synced）推进 → schema lease/version 广播 → MySQL 客户端轮询 job 状态 | **同步立即执行**：`Domain::execute_ddl` 持 `inner` 写锁，构造 `Job` 推入 `inner.jobs`，调用 `sealdb_ddl::execute_ddl`，成功标记 `JobState::Synced`、失败 `Cancelled`；失败时恢复 DDL 前 meta 快照并持久化 Cancelled 作业（:1201-1260，ADR-0016/0019） | **S2**（架构简化）/ D3,D5,D10 | 无 DDL owner、无多 schema state、无异步 job 队列与幂等重试；与 `pkg/ddl/alter.rs:3` 注释 “multi-schema-state jobs” 一致 |
| DDL 作业表 | `mysql.tidb_ddl_jobs` 持久化表，跨重启可见 | 成功/失败 job 历史写入 meta `DDLJobs` hash（JSON `Job`，上限 100 条），启动/重载恢复；`ddl_jobs()` 倒序返回合并历史 | S2 / D10 | `SHOW DDL JOBS`/`ADMIN SHOW DDL JOBS` 已可跨重启观察已完成作业；仍无异步队列/多 schema state |
| 元数据锁 | 集群级 MDL（TiDB `pkg/meta/model` + `pkg/domain` MDL 表） | 进程内 `MdlTable`（`Mutex`）+ 跨进程**临时文件锁** `temp_dir()/sealdb-meta.lock`（Linux 上为 `/tmp/sealdb-meta.lock`，macOS 上为 `$TMPDIR/sealdb-meta.lock`）（`meta_file_lock` :1566，写 pid + `kill -0` 活性检测 + 120s 过期） | S2 / D7 | 单机/共享目录临时锁，非分布式锁；锁文件位于系统临时目录，权限与多用户隔离弱 |
| Schema lease | 默认 ~1s lease，到期触发表结构版本检查（8027） | `SchemaLeaseState { lease: Duration::ZERO }` 默认为零，`check_schema_lease` 直接放行（:617）；需显式 `set_schema_lease` 开启 | S2 / D10 | 默认关闭 VLE 一致性检查，与 TiDB 默认行为不同 |
| 统计持久化 | `mysql.stats_meta`/`stats_histograms`/`stats_buckets`/`stats_top_n` 等表 | **单个 KV 键** `STATS_STORAGE_KEY`，`persist_stats` 整块 `stats.encode()` 写回（:846-851），`load_stats` 整块解码（:1527） | S2 / D10,D5 | 无增量写、无事务内可见性、无历史;大统计全量重写；与 `infoschema/tables.rs` 中 `column_statistics` 空表一致 |
| 统计版本 | 每表 `stats_meta.version`，版本 1/2 差异决定直方图/CMSketch/NDV | `analyze_version: AtomicU64` **域级全局**，注释 :110 “TiDB session-scoped in TiDB; the executor sees only the domain, so the last assignment is kept here” | S2 / D9 | 会话级变量被提升为全局最后写入值，并发会话互相覆盖 |
| 元数据存储 | 独立 meta 事务（`meta` 前缀写 TiKV） | `load_meta` 扫描 `m`~`n` 前缀；`persist_meta` 在**文件锁**下用 `Mutator::pending_changes()` 只写与基线不同的 `set/delete` 差量键，提交成功后 `commit_changes()` 推进基线（ADR-0020） | S2 / D5,D7 | 已消除全量元数据重写；仍为进程级文件锁互斥、全量 meta 加载，多节点并发 `--store tikv` 依靠文件锁仅对本机有效 |
| 内存/外部状态 | 多实例经 PD/etcd 协调 | `shutdown_requested`、`connections`、`table_locks`、`resource_groups`、`split_boundaries`、`bdr_role` 均为进程内内存态 | S2 / D6,D10 | 多节点不共享；`SPLIT TABLE` 的 `split_boundaries` 去重仅本进程有效 |
| 连接/会话 | `info` / `processlist` 全局注册表 | `connections: HashMap<u64, ConnState>` + 线程局部发布 processlist 行（`infoschema.rs:58`） | S2 / D9 | 注释 “cluster/TiKV/processlist I_S” 属 completeness wave |

### 2.1 关键信号核实（E1）

- `Domain::execute_ddl`（:1201-1260）：持有 `inner` 写锁，整个 DDL 同步完成；2026-12-31 起 `infoschema()`/`ddl_jobs()`/`schema_snap()`/`peek_*`/`check_sequence()` 使用共享读锁（§8）。
- `Inner.jobs: Vec<Job>`（:145）已通过 `DDLJobs` hash 随 meta 持久化并恢复（ADR-0016/0019）。
- `schema_lease` 初始 `lease: Duration::ZERO`（:295-298），`check_schema_lease`（:617）在 zero 时跳过 8027。
- `persist_stats`（:846-851）整块覆盖单键；`load_stats`（:1527）启动时解码。

## 3. 性能设计评述（非语言本身）

- **域锁串行化**：`inner: Mutex<Inner>` 同时保护 `meta`、`infoschema`、`jobs`、`auto_*` 缓存；所有会话的 `infoschema()` 读取和 DDL 都竞争同一把锁，DDL/大事务期间会阻塞查询。TiDB 用原子版本号 + 不可变 InfoSchema 快照避免读锁竞争。
- **全量元数据写回**：每次 DDL 提交 `persist_meta` 遍历全部 `encoded_pairs()`，O(元数据总量) 写放大；TiDB 只写变更的 key。
- **统计整体重写**：`persist_stats` 一次写整个 stats blob，ANALYZE/自动分析后全量序列化。
- **跨进程文件锁**：10ms 轮询、最多 200 次（2s 超时），高竞争下 DDL 延迟明显；锁在系统临时目录，容器/CI 环境共享时可能冲突。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| DDL 同步执行、无 owner/多 schema state/持久化 job 队列 | `domain.rs:1201-1245,152,1349` | S2 / D3,D10 | P1 | E1（AU-020；成功/失败 job 历史已持久化，见 §7/§8） |
| 域级单锁 `inner: Mutex<Inner>` 保护元数据与信息模式，读写全串行 | `domain.rs:63,933,1201` | S2 / D5,D7 | P1 | E1（2026-12-31 已改为 `RwLock<Inner>` 拆分读写，写路径仍单锁，见 §8） |
| 元数据全量重写 + 跨进程 `temp_dir()/sealdb-meta.lock` 文件锁 | `domain.rs:1537-1566` | S2 / D5,D7 | P1 | E1（2026-12-31 起 `persist_meta` 改为差量键写入，见 §8 / ADR-0020；全量加载与文件锁仍在） |
| 统计以单 KV blob 全量持久化；`analyze_version` 会话变量被域级原子变量提升 | `domain.rs:846-851,102,309,1527` | S2 / D9,D10 | P2 | E1（AU-022） |
| schema lease 默认 `Duration::ZERO` 关闭 8027 检查 | `domain.rs:295-298,617` | S2 / D9 | P2 | E1 |
| 多节点共享状态（连接、表锁、资源组、split 边界、BDR 角色）仅进程内内存 | `domain.rs:76-114` | S2 / D6,D10 | P2 | E1 |

## 5. 结论

- **模块结论**：`simplified`
- **置信度**：高（核心路径 E1 精读）
- **未覆盖分支 / 下一步**：
  1. 用并发基准量化域锁对查询/DML 吞吐的影响（Phase 4）。
  2. 评估 `--store tikv` 多节点下元数据文件锁与全量重写的一致性风险。

## 6. 修复记录（2026-12-30，ADR-0013 / AU-022）

- **统计分表持久化**：`Domain::persist_stats`（`domain.rs`）不再 `stats.encode()` 写单个 `mstats` 键；改为 `Handle::drain_changes()` 取出 dirty/removed 队列，在 `stats_persist` 互斥锁下于同一 KV 事务逐表 `set`/`delete`。每表键为 `mtabstats:<db>\0<table>`（`pkg/statistics/handle/mod.rs`），载荷含 `dropped` 标记以持久化 `DROP STATS` 软删除行；旧 `mstats` 单 blob 在 `load_stats` 启动时一次性迁移为分表键并删除，随后只写分表键。新增 `Handle::drain_changes` / `snapshot_table_entries` / `decode_table_entries` 与 `stats_table_key` / `stats_table_scan_end`；`tests/integrationtest/src/lib.rs` 的 `reset_tikv_schemas` 同步扫描删除 `mtabstats:` 前缀键。
- **`tidb_analyze_version` 会话隔离**：删除 `Domain.analyze_version` 全局 `AtomicU64` 与 `set_analyze_version`；`sealdb-expression` 增加线程局部 `ANALYZE_VERSION`（`set_analyze_version`/`analyze_version`/`DEFAULT_ANALYZE_VERSION`），`Session::execute_one_inner` 从本会话 sysvar 发布，`AnalyzeExec` 读取。
- **调试残留**：删除 `range_est.rs` / `explain.rs` / `planbuilder.rs` 中 3 处 `SEALDB_DEBUG_EST` 热路径环境变量读取与 stderr 输出。
- **测试**：`pkg/statistics` 新增分表增量/软删除持久化单测；`pkg/domain` 新增旧 blob 迁移与增量读写/删除恢复单测；统计相关集成套件（`statistics/handle`、`statistics/integration`、`statistics/lock_table_stats`、`executor/analyze`）与 memory 全量回归通过。
- **残余**：CMSketch / 列相关性等 stats v2 完整估计子集延后；`LOCK STATS` / extended stats / FM sketch 元数据仍为内存态，未纳入分表持久化（见 ADR-0013 边界）。


## 7. 修复记录（2026-12-31，ADR-0016 / AU-020 部分）

- **DDL job 历史持久化**：`pkg/meta/meta.rs` 新增 `DDLJobs` hash（`Mutator::put_ddl_job` / `list_ddl_jobs`），JSON 保存已完成 `Job`，按 id 排序并限制 `MAX_DDL_JOB_HISTORY = 100` 条；`Domain::execute_ddl` 将成功 job 与 schema 元数据写入同一 meta 事务，`Domain` 启动与 `reload_schema_from_storage` 恢复 job 列表，新 job id 取现有最大 id + 1。
- **事务回滚一致**：`SchemaSnap` 增加 `jobs` 快照，`restore_schema` 恢复 `inner.jobs`，显式事务回滚不再残留已回滚的 DDL job。
- **测试**：`pkg/domain` 新增 `ddl_job_history_tests`（重启恢复、id 递增、rollback 恢复）；集成套件 `executor/infoschema_reader`、`infoschema/infoschema` 通过。
- **残余**：DDL 仍同步执行、无异步 owner/lease/多 schema state；`inner` 读写锁拆分与失败 job 持久化已见 §8；元数据全量重写与集群态内存化仍 open。

## 8. 修复记录（2026-12-31，ADR-0019 / AU-020 部分）

- **`inner` 读写锁拆分**：`Domain.inner` 由 `Mutex<Inner>` 改为 `RwLock<Inner>`；`infoschema()`、`schema_snap()`、`ddl_jobs()`、`peek_auto_id()`、`peek_auto_random()`、`next_global_auto_id()`、`check_sequence()` 使用共享读锁，DDL/重载/事务提交回滚/auto-id/handle/auto-random/sequence 写入持独占写锁。并发只读请求不再互相串行，写者仍阻塞读者。
- **失败 DDL 作业持久化**：`execute_ddl()` 失败时将 `JobState::Cancelled` + `end_time` 保留在 `inner.jobs` 并写入 meta `DDLJobs`（autocommit 立即持久化，显式事务沿用 `defer_persist`，回滚由 `SchemaSnap` 撤销）；不恢复 DDL 前 meta 快照，保留 TiDB 多对象 `DROP SEQUENCE a, missing` 先删 `a` 再报错的已观察语义（集成用例 `ddl/sequence`）；更新 ADR-0016 中失败 job 仅内存的条款。
- **元数据增量持久化（同轮，ADR-0020）**：`Mutator` 新增 `persisted` 基线与 `pending_changes()`/`commit_changes()`，`Domain::persist_meta` 只写差量键并在 KV 提交成功后推进基线；提交失败保留旧基线可重试（详见 `meta/meta.md` §6）。
- **测试**：`pkg/domain` 新增 `inner_rwlock_tests::concurrent_infoschema_reads_and_ddl_complete` 与 `ddl_job_history_tests::failed_ddl_job_persists_and_reloads`；`sealdb-meta --lib` 12/12、`sealdb-domain --lib` 11/11 通过。
- **残余**：仍为同步单写者 DDL，无异步 owner/job 队列/多 schema state/进度取消；`inner` 仍为单一 `RwLock`，全量 meta 加载、跨进程文件锁与集群态内存化未变。
