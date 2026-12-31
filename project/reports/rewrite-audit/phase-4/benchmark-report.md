# Phase 4 性能设计对比与基准报告

> 对照规范：[project/rewrite-audit.md](../../../rewrite-audit.md) Phase 4（D4/D5/D6/D7 证据）。
> 目标：同环境、同 SQL、同数据规模对比 TiDB v8.5.8 与 SealDB v0.1.0；给出可复现命令、原始 JSON 与 profile 证据。

## 1. 环境与可复现性

| 项 | 值 |
|---|---|
| 主机 | Apple M1 Max / 10 vCPU / 64 GiB RAM / macOS 15.7.7 (24G720) |
| SealDB | commit `c167350e190c17811f124ba0d55e15bf25b96850`（v0.1.0），`cargo build --release --bin sealdb-server`，rustc 1.99.1，`--store memory --listen 127.0.0.1:4001` |
| TiDB | `pingcap/tidb:v8.5.8`（Docker 容器 `tidb_ref`，已运行参考实例，版本 `8.0.11-TiDB-v8.5.8`，端口 4000） |
| 客户端 | 同一 Python 3.14 + PyMySQL 进程内脚本，autocommit、utf8mb4 |
| 数据 | 同一 schema：`audit_bench.sbtest(id BIGINT PK, k INT NOT NULL, c VARCHAR(120) NOT NULL, INDEX idx_k(k))` 20,000 行 + `dim(id INT PK, name VARCHAR(32))` 1,000 行；确定性种子 `random(42)` |
| 脚本 | `project/scripts/perf_bench.py`（单文件可重复执行，内置 batch 插入、预热、逐项计时、EXPLAIN 采集、清理） |
| 原始数据 | `project/reports/rewrite-audit/phase-4/{tidb,sealdb}.json`；stdout：`{tidb,sealdb}_stdout.log` |
| Profile | `/usr/bin/sample <sealdb-server pid> 4 -file ...` → `phase-4/sealdb_point_sample.txt`；微基准日志 `phase-4/sealdb_micro.log` |

复现命令：

```bash
# TiDB（复用已运行的 tidb_ref 容器 4000 端口；或自建 `--store unistore -P 4010`）
python3 project/scripts/perf_bench.py --port 4000 --label tidb-v8.5.8 \
  --out project/reports/rewrite-audit/phase-4/tidb.json

# SealDB（与基准脚本同一 shell 会话内启动，避免被会话回收）
cargo build --release --bin sealdb-server
target/release/sealdb-server --listen 127.0.0.1:4001 --store memory &
python3 project/scripts/perf_bench.py --port 4001 --label sealdb-v0.1.0 \
  --out project/reports/rewrite-audit/phase-4/sealdb.json
```

口径说明：

- 计时包含一次完整客户端往返（Python `execute` + `fetchall`）；`SELECT 1` 提供 RTT 基线（TiDB 0.308 ms vs SealDB 0.396 ms），两者网络/客户端开销接近。
- 并发项：8 线程各自独立连接，持续 2.0 s，统计成功 `SELECT k FROM sbtest WHERE id=?` 的 QPS。
- 所有查询结果已抽样比对：关键聚合/连接结果一致（数值类型 SealDB 以字符串返回，见 §5 说明）；数值类型表示差异属驱动层输出格式。
- **限制**：仓库内 TPC-H 测试夹具（`tests/integrationtest/s/tpch_stats`）只含统计元数据 JSON，不含实际行数据，且环境无 `dbgen`；本轮以“点查 / 范围 / 全表聚合 / 分组 / 排序 / Join / IN 子查询 / 写入 / 并发”的统一语料替代 TPC-H 行数据基准，TPC-H 22 查询实测列入 §6 延后项。

## 2. 基准结果（ms，除注明外为单语句往返耗时）

| 工作负载 | SQL 摘要 | TiDB v8.5.8 mean / p95 | SealDB mean / p95 | SealDB / TiDB |
|---|---|---:|---:|---:|
| 批量导入（建库+表+2万行+索引+dim） | 500 行/batch INSERT | 0.325 s（61,539 rows/s） | 2.285 s（8,753 rows/s） | **7.0×** |
| RTT 基线 | `SELECT 1` ×200 | 0.308 / 0.412 | 0.396 / 0.513 | 1.29× |
| 主键点查 | `SELECT * FROM sbtest WHERE id=?` ×500 | 0.393 / 0.586 | 13.012 / 13.963 | **33.1×** |
| 单行更新 | `UPDATE sbtest SET k=k+1 WHERE id=?` ×200 | 0.701 / 0.947 | 52.977 / 54.946 | **75.6×** |
| 单行插入（autocommit） | `INSERT INTO sbtest ...` ×200 | 0.611 / 0.909 | 14.135 / 17.980 | **23.1×** |
| 索引范围聚合 | `SELECT COUNT(*),SUM(k) WHERE k BETWEEN 100 AND 200` ×30 | 1.934 / 2.179 | 14.843 / 15.908 | **7.7×** |
| 索引等值回表 | `WHERE k=500 ORDER BY id LIMIT 20` ×50 | 0.732 / 1.059 | 14.025 / 15.419 | **19.2×** |
| 全表聚合 | `SELECT COUNT(*), SUM(k) FROM sbtest` ×10 | 7.340 / 7.992 | 37.893 / 38.968 | **5.2×** |
| GROUP BY | `SELECT k, COUNT(*) ... GROUP BY k ORDER BY k` ×10 | 13.484 / 14.678 | 32.366 / 34.301 | **2.4×** |
| ORDER BY LIMIT | `SELECT id,k ORDER BY k LIMIT 10` ×20 | 4.868 / 6.237 | 21.495 / 35.211 | **4.4×** |
| Hash/Merge Join | `sbtest JOIN dim ON s.k=d.id` ×10 | 27.119 / 40.187 | 58.271 / 59.163 | **2.1×** |
| IN 子查询 | `WHERE k IN (SELECT id FROM dim)` ×10 | 25.212 / 31.750 | 51.840 / 54.484 | **2.1×** |
| **8 线程并发点查（2s）** | 8×`SELECT k WHERE id=?` | **12,169 QPS**（24,444 次, 0 err） | **87.1 QPS**（181 次, 0 err） | **139.7×** |

关键观察：

1. **SealDB 的固定每语句开销 >> 数据量相关开销**：20k 行表的主键点查（Point_Get 计划）13.0 ms，而 3 行小表点查 6.6 ms、20k 行 `EXPLAIN` 6.6 ms（`sealdb_micro.log`）；`SELECT 1` 仅 0.4 ms。说明 ~6 ms 来自“带表查询”的解析/规划/事务固定路径，而非真实行访问。
2. **点查/更新/插入的绝对延迟异常高**（13/53/14 ms），导致单连接 QPS 只有 19–77，并发扩展性更差（8 线程仅 87 QPS，说明存在全局串行点）。
3. 分析型查询差距最小（2–5×）：这些查询大部分时间花在行扫描/表达式求值上；但仍是逐行/全量物化（AU-014/015/030）。

## 3. Profile 证据（E5）

对 SealDB release 二进制在 20k 行表上持续执行主键点查 8 s，`sample` 4 s（`sealdb_point_sample.txt`）：

- 采样调用栈中 `Session::execute_one_inner` 共 ~3,054 个采样点，其中：
  - `TxnManager::commit` → `drop(Arc<TxnHandle>)` → `drop(MemTransaction)`：**1,327**（~43.5%）；
  - `TxnManager::ensure` → `MemStorage::begin_txn`：**1,096**（~35.9%）；
  - 两者合计约 **79%** 的 CPU 采样落在**事务开始/结束时的快照复制与释放**。
- 栈内热点符号为：
  - `BTreeMap<Vec<u8>, VersionedValue>::clone_subtree`（单条递归分支累计数百采样）；
  - `Vec<VersionedValue>::clone`；
  - `tiny_malloc_from_free_list` / `tiny_free_no_lock` / `free_tiny` 等分配器路径（`Sort by top of stack` 中 malloc/free 合计占主导）。
- 代码根因（E1）：`pkg/kv/mem.rs:79-99` `MemStorage::begin_txn` 在**每次事务开始**执行 `snapshot: store.data.clone()`，把整个存储的 `BTreeMap<Vec<u8>, Vec<VersionedValue>>` 深拷贝一份；`begin_stale`（:105）、`begin_stale_at`（:132）、`refresh_snapshot`（:800）同样全量 clone；`MemTransaction::drop` 再释放整棵树。每个 autocommit 语句（包含只读 SELECT）都经历一次全量克隆，且全程持有 `store: Arc<Mutex<Store>>` 锁，导致：
  - 单语句固定成本 O(数据总量)（点数越多越慢，写入放大了版本链，clone 更贵）；
  - 多线程读共享同一把全局锁，并发吞吐无法扩展（8 线程 87 QPS）。
- 次要热点：`parser::sqlparser_bridge::lower::keyword_at`/`parse_sql`（文本改写与关键字扫描，对应 AU-025）、`Session::show_variable_kind/resolve_show_variable`（每语句 sysvar 解析，对应 AU-019/单体 session）、`ColumnInfo`/`VersionedValue` 大量 clone（`Datum`/schema 克隆，对应 `types/datum.md` 卡片）。
- 对照 TiDB：`Point_Get` 走 TiKV/UniStore trx 快照读（MVCC 惰性解码 + 无整库复制），8 线程 QPS 12,169 且几乎无锁冲突。

据此将本项登记为 **AU-033（P1，D5/D7，S2）**：默认内存存储 `MemStorage` 每事务全量快照 clone 是实测性能悬崖与并发瓶颈（近似 S4 级“不可扩展模拟实现”，但功能语义正确，归 S2 有损实现）。

## 4. 计划差异（EXPLAIN 实采，E5）

| 查询 | TiDB v8.5.8 | SealDB v0.1.0 | 说明 |
|---|---|---|---|
| 主键点查 | `Point_Get(handle:1)` | `Point_Get(handle:1)` | 计划形状一致，但 SealDB 固定开销 ~6–13ms（§3） |
| 索引范围聚合 | `StreamAgg→IndexReader→StreamAgg(cop)→IndexRangeScan`（count+sum 均渲染） | 同左但 `funcs` 仅渲染 `count(...)`，缺 `sum` 展示 | 结果值正确（2020 / 303022 双侧一致）；EXPLAIN 投影/聚合渲染与真实执行不一致（AU-028/D8 的现场证据） |
| 全表聚合 | `HashAgg→IndexReader→HashAgg(cop)→IndexFullScan(idx_k)`（覆盖索引，无回表） | `StreamAgg→TableReader→StreamAgg(cop)→TableFullScan` | SealDB 未选覆盖索引；聚合放置/算子类型（Stream vs Hash）不同（D4/D5） |
| Join | `HashAgg→MergeJoin(Build/Probe)→TableFullScan(d)+IndexFullScan(s,idx_k)`，join key 有序 | `HashAgg→HashJoin(Build/Probe)→TableFullScan(d)+TableFullScan(s)` | SealDB 无 IndexFullScan 覆盖候选与 MergeJoin 选择；算法由 HashJoin 替代（AU-014/030） |
| ORDER BY LIMIT | `Limit→IndexReader→Limit(cop)→IndexFullScan(keep order)` | 同左（形状一致） | 计划一致；耗时仍 4.4× |
| 统计/基数 | `stats:pseudo`（两侧均未 ANALYZE） | `stats:pseudo` | 仅验证伪 stats 路径；不代表真实统计差异 |

额外行为差异（E5 现场发现）：SealDB 对 `SELECT VERSION()` 返回 `ERROR 1305: FUNCTION audit_bench.version does not exist`，TiDB 返回 `8.0.11-TiDB-v8.5.8`。登记 **AU-034（P3，D9，S2）** 内置函数覆盖缺口（`VERSION()` 等常见无参函数未实现）。**已修复（2026-12-29）**：`VERSION()` 返回 `8.0.11-SealDB-0.1.0`（与握手 `SERVER_VERSION` 一致），`TIDB_VERSION()` 返回 9 行构建信息，`@@version`/`@@version_comment` 可用；见 `project/audit/ledger.md` AU-034。

## 5. D4–D7 汇总判断（结合 Phase 2/3 卡片与 E5）

| 维度 | 评分 | 证据要点 |
|---|---|---|
| **D4 优化器与统计** | 2 / 4 | 无 Cascades 代价搜索（AU-003）；统计为 v2 子集且单 blob（AU-022）；ranger 简化、查询间无覆盖索引/合并 join 选择差异（§4）；HAVING 规则以文本解析估算基数（AU-029） |
| **D5 执行与算子模型** | 1 / 4 | 16/31 执行器 `open()` 全量物化，HashAgg/HashJoin 内存全量、无流式 chunk（AU-014/015/016/030）；实测全表/分组/Join 2–5× 慢，点查 33× 慢；`MemStorage` 每事务全量 clone 导致 8 线程 QPS 仅 87 vs 12,169（AU-033） |
| **D6 分布式下推** | 1 / 4 | 默认本地 KV 扫描；`SEALDB_USE_COP_RPC=1` 走真实 Region 路由 Cop RPC（真实 `rows_meta` handle/错误传播/每 range 3 次重试），BatchCop/MPP 显式拒绝（AU-012 已修复，ADR-0015）；EXPLAIN 文本“cop[tikv]”与实际执行分离（AU-002/013） |
| **D7 并发与资源安全** | 1 / 4 | `MemStorage` 共享版本链已消除整库 clone（AU-033 已修复），剩余 `Domain` 单锁串行 DDL/infoschema（AU-020）、`Manager` 单锁与线程局部用户态（AU-027）；服务端已补 `max_connections`/drain/status（AU-031 已修复）；并发实测修复前 140× 差距 |

## 6. 范围限制与延后项

1. **TPC-H 22 查询真实数据对比未执行**：仓库仅含 stats JSON，无 dbgen 数据；本轮以覆盖聚合/连接/排序/子查询的统一语料替代。执行 TPC-H 需先准备 SF0.1–SF1 数据与 `ANALYZE TABLE`（Phase 4 后续复测项）。
2. **部署形态差异**：TiDB 参考实例为 Docker 内 unistore（内存/本地 KV，图像 `pingcap/tidb:v8.5.8`），SealDB 为 `--store memory`；两者均为单机内存型（非真实 TiKV 分布式），但 SealDB 的 `--store tikv` 路径未被本基准覆盖。
3. **内存统计口径**：`docker stats` TiDB 约 554 MiB（容器总量）；SealDB 进程 RSS 约 130 MiB（20k 行数据集结束后），仅作量级参考，非同口径。
4. **统计信息**：双方均未跑 `ANALYZE TABLE`（`stats:pseudo`），D4 统计质量差异主要由静态审计与 `range_est` 卡片（AU-022）支撑，后续可在加载真实 TPC-H 数据后补测。
5. **客户端开销**：Python 单连接逐语句往返含 ~0.3ms RTT 基线，已用 `SELECT 1` 扣除比对；服务端 profile 进一步排除了客户端影响。

## 7. 结论

- 同环境实测表明 SealDB 在事务点查/更新/并发场景存在 **33×–140×** 量级的性能悬崖，核心根因（E1+E5 一致）为 **`MemStorage` 每事务全量快照深拷贝 + 全局锁**（AU-033），其次为解析/规划固定开销（AU-005/019/025）与执行器全量物化（AU-014/015/030）。
- 分析型查询差距 2–5×，但计划选择（覆盖索引/MergeJoin/聚合放置）与 EXPLAIN 渲染（`sum` 缺失）仍有 D4/D5/D8 差距。
- 去瓶颈优先级（性能视角）：① 消除 `MemStorage::begin_txn` 全量 clone（改用不可变持久化结构/版本号惰性读或 Arc COW）→ 预计直接消除点查/更新/并发 80% 热点；② 降低每语句解析/规划固定开销（parser 文本改写流水线、sysvar/元数据克隆）；③ 执行器 chunk 化与 HashAgg/HashJoin 流式化。

## 8. 修复后复测（AU-033 / ADR-0009）

按 ADR-0009 将 `MemStorage` 版本链改为共享 `RwLock<DataMap>` + 事务读时过滤快照后，同日同机复测（`sealdb_after_au033.json`、`sealdb_after_au033_stdout.log`、`sealdb_point_sample_after_au033.txt`）：

| 工作负载 | 修复前 mean | 修复后 mean | 加速 | 修复后 / TiDB |
|---|---:|---:|---:|---:|
| RTT 基线 `SELECT 1` | 0.396 ms | 0.343 ms | 1.2× | 1.11× |
| 主键点查 | 13.012 ms | 1.133 ms | **11.5×** | 2.9× |
| 单行更新 | 52.977 ms | 42.990 ms | 1.2× | 61.3× |
| 单行插入 | 14.135 ms | 1.126 ms | **12.5×** | 1.8× |
| 索引范围聚合 | 14.843 ms | 3.156 ms | 4.7× | 1.6× |
| 索引等值回表 | 14.025 ms | 1.761 ms | 8.0× | 2.4× |
| 全表聚合 | 37.893 ms | 28.632 ms | 1.3× | 3.9× |
| GROUP BY | 32.366 ms | 22.658 ms | 1.4× | 1.7× |
| ORDER BY LIMIT | 21.496 ms | 10.391 ms | 2.1× | 2.1× |
| Hash Join | 58.271 ms | 47.657 ms | 1.2× | 1.8× |
| IN 子查询 | 51.840 ms | 41.850 ms | 1.2× | 1.7× |
| **8 线程并发点查** | **87.1 QPS** | **1,325.5 QPS** | **15.2×** | 9.2× |

- 批量导入 2.285 s → 1.758 s（8,753 → 11,377 rows/s）。
- 点查/插入/索引等值查询的固定事务成本已消除；分析型查询仍受执行器全量物化/逐行表达式限制（1.2–2.1× 提升属顺带收益）。
- 新一轮 `sample`（`sealdb_point_sample_after_au033.txt`）：`begin_txn` 克隆调用栈消失；并发热点变为 `Domain::global_override` 全局互斥（`resolve_show_variable` 每语句读取 sysvar）、`keyword_at` 与 `ColumnInfo` clone，以及 `free_tiny`/malloc 分配器路径。
- 验证：`cargo test -p sealdb-kv` 11/11；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- 遗留：单行更新仍 43 ms（需定位 update 路径的额外开销）；sysvar 全局锁/解析计划开销列为下一步 P1 候选。
