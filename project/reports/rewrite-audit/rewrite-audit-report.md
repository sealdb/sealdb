# SealDB vs TiDB v8.5.8 重写保真度审计报告

- **审计对象**：SealDB v0.1.0（commit `c167350e190c17811f124ba0d55e15bf25b96850`）对照 TiDB v8.5.8
- **审计规范**：[project/rewrite-audit.md](../../rewrite-audit.md)
- **审计产物**：
  - 自动基线：`reports/rewrite-audit/phase-0/{summary.md,baseline.json}`
  - 优先级队列：`audit/priority-queue.md`、`reports/rewrite-audit/phase-1/priority.json`
  - 发现账本：`audit/ledger.md`（AU-001 ~ AU-035）
  - 对照卡：`audit/cards/**`（45 个 >1000 行文件全覆盖 + 包级 README 共 25 个包（覆盖全部基线包））
  - 缺口清单：`audit/gaps.md`
  - 性能基准与 profile：`reports/rewrite-audit/phase-4/benchmark-report.md`、`phase-4/{tidb,sealdb}.json`、`phase-4/sealdb_point_sample.txt`
- **审计日期**：2026-12-29

---

## 1. 执行摘要

### 三句话结论

1. **移植（S0/S1）**：类型/Datum、errno、`metric_tables`、统计范围估计（stats v2 核心）、分区裁剪算法、MySQL 协议基础帧、MySQL 语法桥接的大部分语义是**真实实现**，不是空壳；全仓 0 `unsafe` / 0 `todo!` / 0 `unimplemented!`，497 个单元测试、255 个集成金样套件（246 green / 9 local / 0 pending）可运行。
2. **简化（S2）**：系统的主要形态是**单机内存、同步全量物化的简化引擎**——默认 `MemStorage` 每事务整库快照克隆（AU-033）、执行器 16/31 全量物化（HashJoin 等值路径已改为 build 侧物化 + probe chunk 流式，AU-030 部分；HashAgg 已支持增量分组/流式分区/多轮递归 spill 与有序流式 StreamAgg，AU-015 部分；Apply 已按外层 chunk 流式输出，AU-016 部分），HashAgg 无并行 partial aggregation（AU-015）、DDL/Domain 同步单锁 + 内存 job（AU-020/021）、元数据/统计/权限持久化已分别改为差量键（AU-020/ADR-0020）、按表分键（AU-022）、按账号分键增量提交（AU-027/ADR-0024），`pkg/meta/model/partition.rs` 等 meta 模型耦合仍见 AU-032、分布式执行范围已收敛为单机 KV 默认 + Cop RPC 显式 opt-in，BatchCop/MPP 显式拒绝（AU-012，ADR-0015）、parser 以 88 个生产文本改写（+1 测试）与伪 schema 替代 goyacc 文法（AU-025；`lower.rs` 的 2 块 16 个线程局部状态与 `parser.rs` 的 8 组会话模式线程局部已迁入显式 `ParseContext`，ADR-0018/0022）——与 TiDB 在行为语义、性能和并发扩展性上存在系统性差距（Phase 4 实测点查慢 33×、并发吞吐低 140×）。
3. **模拟（S3/S4）**：存在**生产可达的黄金金样伪装**：`Session::execute_one_inner` 在规划前无条件调用 4 个 `casetest` 拦截器（按 schema 名 + SQL 文本返回预录 EXPLAIN 或伪造错误、执行后覆盖 warnings，内嵌 12,441 行数据，AU-018）；`explain.rs` / 7 个 `explain_*.rs` 按 schema/SQL 返回预录 TiDB EXPLAIN（8 文件 40,342 行中混有 schema 门控，AU-001/002）；另有若干以 `__sealdb_*` 合成符号/哨兵（AU-004/008/013/021/025/028）连接展示与执行。未发现纯 S4 整体绕过执行器，AU-012 原远程 Cop/BatchCop/MPP 分支的伪造 handle、静默回退与伪 MPP 模拟已按 ADR-0015 清理（真实 rows_meta handle/错误传播/Region 重试，BatchCop/MPP 显式拒绝）。

### 双轴结论

| 轴 | 评分（0–4） | 结论 |
|---|---:|---|
| **轴一：行为对齐度** | **3 / 4（有条件）** | 255 个集成套件 246 green，常见 SQL/DML/DDL/TPC-H 形状可运行；但 explain/casetest 相关结果由 S3 拦截器“漂白”，且认证（密码不校验）、`SELECT VERSION()` 等存在真实行为缺口（AU-031/034），不能仅凭绿样宣布行为等价 |
| **轴二：实现保真度 / 工程质量** | **1.67 / 4**（D1–D12 均分 20/48） | 核心路径存在 S3（P0×3）与大面积 S2；结构上为 10 万行级单体文件 + 线程局部状态耦合 + 简化存储/执行/分布式模型；性能与并发存在悬崖 |

综合判断：**核心框架“可用原型”，偏向简化实现，并在 EXPLAIN/会话测试路径存在必须移除的模拟层；离生产级 TiDB 兼容实现有明显距离**。

---

## 2. 维度评分表（D1–D12）

| 维度 | 分值 | 评分依据（证据索引） |
|---|---:|---|
| **D1 结构与文件映射一致性** | 2 | 包/符号大体映射；但 6 个 ≥8k 行单体与职责混杂（`planbuilder.rs` 63,946 行/1,154 函数、`session.rs` 34,571 行、`lower.rs` 25,778 行、`explain.rs` 19,210 行、`evaluator.rs` 15,400 行，AU-005/019/025）；manifest 159/188 为 `partial`、22 `stub`、61 rust-only 43,986 行 |
| **D2 依赖方向** | 2 | AST 承载 planner/executor 运行态字段与原文（AU-026）；`join/apply.rs` 与 `cte.rs` 执行期反向依赖已改为 builder 注入 `SubqueryRunner`/`CteRunner`（AU-016，残余仅子查询 JOIN/派生表边界与 Apply 并行）；分区裁剪放入 meta model 使 meta→parser/types/util（AU-032）；会话态跨 crate 经线程局部广播（AU-019）；EXPLAIN 展示元数据写入执行槽位（AU-013/028） |
| **D3 框架移植忠实度** | 2 | parser 由 goyacc 替换为 `sqlparser-rs`+文本改写桥接（AU-025）；Cascades 退化为 1-group 骨架且结果丢弃（AU-003）；DDL/Domain 异步多 state 改为同步单锁（AU-020）；分布式=本机 KV 默认 + Cop RPC 显式 opt-in，BatchCop/MPP 显式拒绝（AU-012，ADR-0015） |
| **D4 优化器与统计** | 2 | 无代价模型搜索，全靠 RBO（AU-003）；统计 v2 子集（AU-022；持久化已按表分键增量提交，CMSketch/相关性延后）；ranger 前缀子集（AU-009）；cop 可下推改为 `infer_pushdown.go` 闭集白名单与签名级判定（AU-010 已修复）；HAVING 规则用 EXPLAIN 文本估算基数并硬编码 0.8 系数（AU-029）；实测未选覆盖索引/MergeJoin（§4） |
| **D5 执行与算子模型** | 2 | 16/31 执行器 `open()` 全量物化（AU-014/015/016/017/030）；HashAgg 无并行 partial 但支持增量分组/多轮递归 spill，有序 GROUP BY 与标量聚合由 StreamAgg 流式产出、HashJoin 等值路径已 build 侧物化 + probe chunk 流式但无并行/多轮 spill/full/merge/index、Apply 已按外层 chunk 流式但默认单线程且反向依赖 planner、非等值退化笛卡尔；`MemStorage` 每事务整库 clone（AU-033）；实测点查 33×、全表 5.2×、8 线程 140× 慢 |
| **D6 分布式下推** | 1 | 默认本地 KV 扫描；Cop RPC 由 `SEALDB_USE_COP_RPC=1` 显式启用，使用真实 rows_meta handle、错误传播与 Region 重试；BatchCop/MPP 显式拒绝（AU-012，ADR-0015）；`CLUSTER_*` 虚拟表恒空（AU-023）；`cop[tikv]` 仅 EXPLAIN 文本 |
| **D7 并发与资源安全** | 1 | `MemStorage` 全局 `Mutex` + 全量快照 clone（AU-033）导致 8 线程 QPS 仅 87；执行算子无并行 worker、spill 默认关闭（HashAgg 已支持多轮递归分区与有序流式 StreamAgg，AU-015 部分）；DDL/infoschema 单锁串行（AU-020）；无连接上限/优雅 drain（AU-031）；热路径 env 读取（AU-007，2026-12-30 已修复清理） |
| **D8 简化/模拟账本（S0–S4）** | 1 | 核心解释路径含 P0 级 S3 golden 伪装（AU-001/002/018）；6 条混合 S3（AU-004/013/023/028/029/030）；原 S2/S4 AU-012 已修复（ADR-0015）；合成符号/哨兵跨层（AU-004/008/021/025），展示与执行语义未分离 |
| **D9 边界语义** | 2 | 密码完全不校验、握手固定 scramble（AU-031）；多语句 naive `;` 截断破坏字符串（AU-031）；预处理参数拼 SQL 文本（AU-031）；`SELECT VERSION()` 不存在（AU-034）；`IMPORT INTO` 仅校验后静默 no-op 返回成功（AU-035）；子分区被剥离、`ALGORITHM/LOCK` 空操作（AU-021）；较多类型/函数分支未全覆盖 |
| **D10 事务/DDL/可观测性** | 1 | DDL 同步单锁、job 仅内存两态、无 owner/lease/多 state/恢复（AU-020）；元数据/统计/权限持久化已改为差量/分表/分账号增量提交（AU-020/022/027）；无持久化 job 表与真实集群状态；`INFORMATION_SCHEMA.CLUSTER_*` 空、`TIDB_INDEX_USAGE` 全零（AU-023）；几乎无 metrics/trace（TiDB `pkg/metrics` 3,654 行、`pkg/disttask` 14,593 行等未移植） |
| **D11 测试有效性与代码健康** | 2 | 0 unsafe/todo/panic、497 单测、255 集成套件；但生产代码 838 处 `unwrap/expect`（Session 395、parser 149、domain 65、privilege 52）；金样被 S3 拦截器可篡改（AU-018）；`infoschema`/`privilege`/`sessiontxn` 单测为 0；大文件/大函数拉低可维护性 |
| **D12 覆盖度与可扩展性** | 2 | 覆盖常用 SQL/DML/基础 DDL/聚合/连接；但 TiDB 关键子系统缺失/极薄：`disttask` 14,593 行、`lightning` 37,780、`ttl` 7,241、`timer` 3,994、`resourcegroup` 1,974、`owner` 944、`autoid_service` 611、`metrics` 3,654、`extension`/`plugin`/`keyspace`/`telemetry`/`structure`/`testkit` 等（baseline §2.1）；`util` 仅 4%、`server` 11%、`store` 17%、`ddl` 32% |

> 平均分：20 / 48 = **1.67 / 4**。评分锚点见 `rewrite-audit.md` §5.3。

---

## 3. 结构与文件映射分析

### 3.1 基线与 manifest

| 指标 | 数值 |
|---|---:|
| Rust 文件 / 总行数 / 生产行数 | 302 / 312,949 / 296,300 |
| 生产函数总数 / ≥300 行 / ≥1000 行 | 7,165 / 66 / 18 |
| 测试属性 / 含测试文件 / `#[ignore]` | 497 / 98 / 0 |
| 生产 `unwrap/expect` / 测试 `unwrap/expect` | 838 / 1,826 |
| `todo!` / `panic!` / `unsafe` | 0 / 0 / 0 |
| Parity manifest：mapped / rust_only | 188 / 61（43,986 行） |
| Manifest 状态：partial / ported / reimplemented / stub | 159 / 3 / 4 / 22 |
| 自动信号：DB 门控 / 合成符号 / env 读取 / explain 文件 | 18 / 171（67 符号）/ 112（60 变量）/ 8 |

### 3.2 大文件与大函数分布（D1/D11）

| 文件 | 行数 | 函数 | ≥300 行函数 |
|---|---:|---:|---:|
| `pkg/planner/core/planbuilder.rs` | 63,992 | 1,154 | 16 |
| `pkg/session/session.rs` | 34,571 | 634 | 5 |
| `pkg/parser/sqlparser_bridge/lower.rs` | 25,778 | 572 | 7 |
| `pkg/planner/core/explain.rs` | 19,210 | 334 | 10 |
| `pkg/expression/evaluator.rs` | 15,657 | 460 | 3 |
| `pkg/executor/builder.rs` | 8,822 | 192 | 3 |
| `pkg/planner/core/rule_predicate_push_down.rs` | 5,310 | 82 | 1 |
| `pkg/ddl/alter.rs` | 5,278 | 94 | 3 |
| `pkg/executor/insert.rs` | 4,569 | 114 | 2 |

- 规划/执行核心逻辑与规则、EXPLAIN 渲染、测试性 golden 逻辑全部内联到超大文件，规则扩展需修改主干（AU-005/019/025）。
- 生产可执行路径曾大量通过 `SEALDB_*` 环境变量控制行为（行为型：AU-006/010/011/012/015/018；调试型：AU-007/019/021/022/030）；2026-12-30 已清理全部热路径调试/行为 env 读取（AU-006/007/010/011 修复，AU-021/025 相关开关移除），仅保留显式配置/运行期参数（store/并发/spill/对象存储/远程 cop 开关）。（AU-007）

### 3.3 “壳文件”/rust_only/包级形态

- **薄壳包**（Rust/TiDB 行数比）：`pkg/util` 0.04×、`pkg/distsql` 0.03×、`cmd` 0.12×、`pkg/server` 0.11×、`pkg/config` 0.06×、`pkg/sessiontxn` 0.10×、`pkg/store` 0.17×、`pkg/executor` 0.39×、`pkg/planner` 1.11×（含 40.3k 行 explain 测试式文件，真实规划代码远小于 TiDB）。
- **rust_only 61 文件 43,986 行**：主要为 parser bridge（`lower.rs` 25,778 行等）、explain 测试式渲染文件、session casetest 拦截器及其数据、`pkg/kv/mem.rs` 轻量存储等——是“实现替代/对拍辅助”集中区，也是 S3/AU-033 的高风险区。
- **manifest 22 个 `stub`**：已逐项闭环归类（18 Cascades 骨架 → AU-003；3 copr → AU-012；1 `expression/vectorized.rs` 27 行 stub → 抽样），见 `audit/gaps.md` §5。
- **包级结论卡**（25 个包 README，覆盖全部基线包）：`planner`、`session` 为 `simulated`；`executor`、`ddl`、`domain`、`parser`、`privilege`、`expression`、`infoschema`、`meta`、`server`、`kv`、`store`、`tablecodec`、`util`、`sessiontxn`、`bindinfo`、`distsql`、`config`、`cmd/tidb-server` 为 `simplified`；`table`、`sessionctx` 为 `missing-deferred`；`types`、`statistics`（范围内）、`errno` 为 `faithful`；详见 `audit/cards/*/README.md`。

### 3.4 自动扫描命中确认（S3/S4 启发式闭环）

- `db_gates` 18 处（`pkg/planner/core/explain*.rs`）全部确认是 schema 门控的 S3（AU-001/002）。
- `explain_files` 8 个：`explain_tpch.rs` 经 `explain_tpch_data.txt` 出静态输出；其余 7 个同源，归 AU-001/002/028。
- `synth_files` 11 个：全部确认为跨层哨兵/合成函数/伪 schema 协议（AU-004/008/021/025）。
- `env_files` 60 个变量：已区分行为型开关与调试打印（AU-006/007/010/011/012/015/018/019/021/022/030）。
- `include_str!` 全仓仅 5 个数据文件（1 个 TPC-H explain 数据 + 4 个 session casetest 数据），全部建卡（AU-001/018）。
- **扫描器盲区（已人工补登）**：`pkg/session/{hint_casetest,integration_casetest,rule_join_reorder_casetest,join_reorder_through_projection}.rs` 通过 `DB` 常量比较绕过 `current_db_name()` 启发式；E1 精读发现并登记为 **AU-018（P0，S3）**。建议补充扫描器 `DB` 常量/`include_str!` 反查规则（工具改进项，非业务代码）。

---

## 4. 性能设计差异（D4–D7，E5 实测）

> 完整方法、环境、逐项数据、原始 JSON 和 profile 见 [`phase-4/benchmark-report.md`](../phase-4/benchmark-report.md)。

### 4.1 同环境基准摘要

环境：Apple M1 Max / 10 vCPU / 64 GiB / macOS 15.7.7；TiDB `pingcap/tidb:v8.5.8`（Docker `tidb_ref`，端口 4000）；SealDB v0.1.0 release（`--store memory`，端口 4001）；同一脚本 `project/scripts/perf_bench.py`，20,000 行 `sbtest` + 1,000 行 `dim`，同 SQL/客户端/主机。

| 负载 | TiDB mean (ms) | SealDB mean (ms) | SealDB/TiDB |
|---|---:|---:|---:|
| `SELECT 1`（RTT 基线） | 0.308 | 0.396 | 1.3× |
| 主键点查 `WHERE id=?` | 0.393 | 13.012 | **33.1×** |
| 单行 UPDATE（PK） | 0.701 | 52.977 | **75.6×** |
| 单行 INSERT | 0.611 | 14.135 | **23.1×** |
| 索引范围聚合 `k BETWEEN 100 AND 200` | 1.934 | 14.843 | **7.7×** |
| 索引等值回表 `k=500 ORDER BY id LIMIT 20` | 0.732 | 14.025 | **19.2×** |
| 全表聚合 `COUNT(*), SUM(k)` | 7.340 | 37.893 | **5.2×** |
| GROUP BY（1000 组） | 13.484 | 32.366 | **2.4×** |
| ORDER BY LIMIT（索引序） | 4.868 | 21.495 | **4.4×** |
| JOIN（20k × 1k） | 27.119 | 58.271 | **2.1×** |
| IN 子查询 | 25.212 | 51.840 | **2.1×** |
| 批量导入吞吐 | 61,539 rows/s | 8,753 rows/s | **7.0×** |
| **8 线程并发点查（2s）** | **12,169 QPS** | **87.1 QPS** | **139.7×** |

### 4.2 Profile 证据（E5 + E1 根因）

- 对 SealDB release 在 20k 行表持续点查 8s，`sample` 4s（`phase-4/sealdb_point_sample.txt`）：
  - `execute_one_inner` 采样中 **79%** 落在 `TxnManager::ensure → MemStorage::begin_txn`（1,096）与 `TxnManager::commit → drop(MemTransaction)`（1,327）；
  - 热点符号为 `BTreeMap<Vec<u8>, VersionedValue>::clone_subtree`、`Vec<VersionedValue>::clone`、`tiny_malloc`/`tiny_free`（分配器主导）；
  - 代码根因（E1）：`pkg/kv/mem.rs:79-99` `MemStorage::begin_txn` 每次事务执行 `snapshot: store.data.clone()` 深拷贝**整个存储**（`begin_stale` :105、`begin_stale_at` :132、`refresh_snapshot` :800 同），且持全局 `store: Mutex<Store>` 锁；每个 autocommit 只读查询也复制整库一次并在事务结束释放整棵树。
- 微基准（`phase-4/sealdb_micro.log`）：3 行小表点查 6.69 ms ≈ 20k 行表点查 6.62 ms ≈ `EXPLAIN` 6.64 ms；20k 行 UPDATE 49.8 ms；`SELECT 1` 0.4 ms。说明带表查询存在 ~6 ms 固定开销（事务快照 clone + 解析/规划固定路径），数据量增长则放大 clone 成本与写版本链。
- 次要热点：`parser::sqlparser_bridge::lower::keyword_at`/`parse_sql`、`Session::show_variable_kind/resolve_show_variable`、`ColumnInfo`/`VersionedValue` 克隆（对应 AU-019/025 及 `types/datum.md`）。**部分修复（2027-01-01，AU-019）**：每语句系统变量开销收口——仅访问 `session_variables`/`global_variables` 的语句才发布会话/全局线程变量（`stmt_reads_sysvar_tables`），`tidb_isolation_read_engines` 改为专用线程局部槽位，`SHOW_VARIABLE_DEFAULTS` 改 O(1) `OnceLock<HashMap>` 索引，全局 sysvar 读取零拷贝（`Domain::with_global_vars`）+ `Cow` 小写键；`resolve_show_variable`/`show_variable_kind` 热点随线性扫描消除。
- 计划与渲染差异（EXPLAIN 实采）：
  - 全表聚合：TiDB 选覆盖索引 `IndexFullScan(idx_k)` + `HashAgg`；SealDB 选 `TableFullScan` + `StreamAgg`（D4/D5 选路差异）；
  - Join：TiDB 用 `MergeJoin` + `IndexFullScan(s, idx_k)`；SealDB 用 `HashJoin` + 双 `TableFullScan`（D4/D5）；
  - 范围聚合：SealDB EXPLAIN 的 `funcs` 只显示 `count(...)` 丢失 `sum` 展示（结果值正确 2020/303022），属展示与真实聚合脱节（D8，叠加 AU-028）。
  - E5 现场发现：`SELECT VERSION()` 在 SealDB 返回 `ERROR 1305: FUNCTION audit_bench.version does not exist`（TiDB 返回 `8.0.11-TiDB-v8.5.8`），登记 AU-034。

### 4.3 设计层解读

- **D4**：RBO-only（AU-003）导致无法根据代价选择覆盖索引/合并连接；统计 v2 子集（AU-022）进一步限制基数判断；`stats:pseudo` 下两侧均无真实统计，差距更体现实现算法差异。
- **D5**：全量物化 + 逐行表达式 + HashAgg/HashJoin 无流式/并行（AU-014/015/030）+ `MemStorage` clone（AU-033）构成 2–75× 的算子/事务级差距。
- **D6**：`cop[tikv]` 展示只是字符串/计划标记；默认本地 KV 扫描，显式 `SEALDB_USE_COP_RPC=1` 走真实 Cop RPC（AU-012，ADR-0015），无 DistSQL 并发/下推收益。
- **D7**：全局锁 + 单线程算子 + 无连接上限（AU-020/027/031/033）；并发扩展性 140× 差距是架构级而非常数级。

---

## 5. 简化账本汇总（S0–S4）

### 5.1 发现统计（AU-001 ~ AU-035）

| 严重度 | 数量 | ID |
|---|---:|---|
| P0 | 3 | AU-001, AU-002, AU-018 |
| P1 | 14 | AU-003, AU-004, AU-012, AU-013, AU-014, AU-015, AU-016, AU-020, AU-021, AU-025, AU-028, AU-030, AU-031, AU-033 |
| P2 | 14 | AU-005, AU-006, AU-008, AU-009, AU-010, AU-017, AU-019, AU-022, AU-023, AU-026, AU-027, AU-029, AU-032, AU-035 |
| P3 | 4 | AU-007, AU-011, AU-024, AU-034 |

| S 级（账本标签） | 数量 |
|---|---:|
| 纯 S3 | 3（AU-001/002/018） |
| S2/S3 混合 | 6（AU-004/013/023/028/029/030） |
| S2/S4 混合 | 1（AU-012） |
| 纯 S2 | 21 |
| S1/S2 混合 | 3（AU-005/024/032） |
| S1 | 1（AU-007） |

### 5.2 S0–S4 分布与面积

| S 级 | 定义 | 包/模块分布 | 面积（基于文件行数，非逐行分类） |
|---|---|---|---:|
| **S0 等价移植** | 算法/常量表/语义等价 | `pkg/types/datum.rs`、`pkg/infoschema/metric_tables.rs`（4,465 行常量表）、`pkg/meta/model/key_hash.rs`、`pkg/errno`、`pkg/statistics/range_est.rs` 核心公式、`pkg/expression`/`types` 多数内建 | 约 7–10k 行（~2.5–3.5%） |
| **S1 惯用适配/准确子集** | Rust 化、模块合并、准确子集 | `pkg/types` 大部分、`pkg/statistics`（范围内）、`pkg/meta` 模型、部分 `pkg/executor`、`pkg/parser/ast`、`pkg/kv` 语义、`pkg/tablecodec` | 约 50–70k 行（~17–24%） |
| **S2 有损简化/子集语义** | 单机/同步/内存物化/单 blob/单锁/文本改写/简化分布式 | `pkg/planner`（除 golden）、`pkg/executor`、`pkg/session`、`pkg/ddl`、`pkg/domain`、`pkg/parser/sqlparser_bridge`、`pkg/privilege`、`pkg/server`、`pkg/kv/mem`、`pkg/store`、`pkg/infoschema` 表实现、`pkg/statistics` 持久化 | 主体约 **75–80%** 生产代码（~220k+ 行） |
| **S3 金样驱动模拟** | schema/SQL 门控返回预录结果/错误/警告，或 golden 驱动占位 | 受影响文件：`pkg/planner/core/explain.rs` + 7 个 `explain_*.rs`（合计 **40,342 行**，其中 `explain.rs` 19,210 行混合真实渲染与门控/静态行）；`pkg/session/` 4 个拦截器（**570 行**）；内嵌数据 **5 文件 12,848 行（约 1.2 MB）**；`pkg/infoschema/tables.rs` 的 `stats_fm_sketch` golden 驱动（AU-023） | 直接模拟分支/拦截器 + 数据：**12,848 行内嵌数据** + 570 行拦截器 + explain 文件 40,342 行（按整文件计达生产代码 **13.6%**；纯门控/预录逻辑行数显著小于该值） |
| **S4 架构绕过** | 核心路径被绕过/伪造分布式 | 无纯 S4 核心绕过；AU-012 原远程分支的伪造 handle/静默回退/伪 MPP 已按 ADR-0015 修复（默认单机 KV + Cop RPC 显式 opt-in，BatchCop/MPP 显式拒绝） | 已修复 |

> 说明：S0–S4 为**发现/模块级分类**而非逐行统计；面积按基线 `prod_lines` 粗估，用于判断去模拟化成本量级。S3 的实际风险核心不是行数，而是 **P0 级生产可达拦截点**：任意用户创建同名 schema（如 `explain_cte`、`tpch50`、`test`）即可能触发预录输出（AU-001/002/018）。

### 5.3 P0/P1 清单与去模拟化优先级（S3）

| 优先级 | ID | 问题 | 位置（SealDB / TiDB 对照） | 修复方向 / 工作量 / ADR |
|---|---|---|---|---|
| **P0-S3** | AU-018 | Session 规划前拦截：返回预录 EXPLAIN/伪造错误、覆盖 warnings、内嵌 1.19MB 数据 | `pkg/session/session.rs:1883-1913,862-883`；4 个 `*_casetest*.rs` + 4 个 `*_data.txt` / TiDB `pkg/session/session.go`（真实执行/规划产出） | 将 4 个拦截器及其数据迁出 `pkg/session`（仅 `#[cfg(test)]` fixture harness 保留）；删除 `override_warnings` 生产分支；把依赖它们的套件改为真执行或标记 fixture-only；回归 255 套件。**S/M（1–2 天）**；需 ADR 记录“集成金样不得在生产路径拦截”约束 |
| **P0-S3** | AU-001 | `explain.rs` 按 schema/SQL 返回预录 TiDB EXPLAIN | `pkg/planner/core/explain.rs:21,25,28,1524,4228-4240` 等 / TiDB `pkg/planner/core/explain.go`（无 schema 特判） | 删除 schema/text 门控与静态 fixture，统一走真实 `ExplainInfo` 渲染；相应用例改为对拍真实计划或仅测试夹具。**M（3–5 天）**；需 ADR 记录 EXPLAIN 兼容性策略（禁止 DB 名特判） |
| **P0-S3** | AU-002 | 通用 EXPLAIN 渲染按 6 个 schema 名替换/追加静态行；`EXPLAIN ANALYZE` 静态覆盖、`num_rpc:1` 硬编码 | `explain.rs:2891-3336,4253-4820,4958-5300`、`test`/`tpch50` 分支 / TiDB `explain.go` | 同上；移除 `optimizer__casetest__*` schema 名常量与 `stats_fm_sketch` 静态占位；EXPLAIN 输出只由真实计划/运行时统计生成。**M**；同属 EXPLAIN ADR |
| **P1-S3/S2** | AU-004, AU-013, AU-028, AU-029, AU-030 | 展示元数据混入执行字段（哨兵/魔法字符串）、`StarOrderProjection`、HAVING 规则解析 EXPLAIN 文本、HashJoin 模拟 MergeJoin 输出 | `rule_semi_join.rs`、`builder.rs`、`physical_plans.rs`、`rule_having_push_down.rs`、`hash_join_v1.rs` / TiDB `physicalplans.go`、`executor/join/*` | 分离 `PhysicalPlan` 执行语义与 `ExplainInfo` 展示；移除 `pushed` 文本标记/`__NOT_IN__` 哨兵，用结构化字段；HAVING 基数改用 `deriveStats`/统计框架；HashJoin 直接输出真实结果即可（无需模拟 MergeJoin 形状）。**L（1–2 周）**；需 ADR“计划层不承载展示字段” |
| **P1-S2** | AU-003 | Cascades 只有 1 group、规则 stub，`maybe_optimize` 结果丢弃 | `pkg/planner/cascades/optimize.rs:35-73`；`planbuilder.rs:1619-1620` / TiDB `pkg/planner/cascades/optimize.go` | 完成代价搜索（memo group/等价类、规则集、cost model），或明确移除 Cascades 入口并只保留 RBO（避免假接口）；**XL（1–2 月）**；需 ADR 决定 RBO-only vs 完整 CBO |
| **P1-S2** | AU-012 | 远程 Cop/BatchCop/MPP 默认关闭，开启时伪造 handle/无重试/单并发 | `pkg/executor/cop_client.rs:1-4,980-1160`；`table_reader.rs:331` / TiDB `table_reader.go` + `store/copr/*` | 清理 fake handle，改为真实 handle 编码与 Region 路由（接入真实 TiKV client）；未实现功能返回 `ER_NOT_SUPPORTED_YET` 而非静默回退；**XL（数周）**；需 ADR“分布式存储接入范围”。**已修复（2026-12-31，ADR-0015）**：默认本地 KV 为单机执行模型；`SEALDB_USE_COP_RPC=1` 走真实 Region 路由 RPC，handle 取 `rows_meta`，失败传播，每 range 重试 3 次；BatchCop/MPP 开关返回 1235；残余仅 Cop 下推算子面与 DistSQL 并行优化 backlog |
| **P1-S2** | AU-014, AU-015, AU-016 | IndexLookUp/IndexMerge 无并行 worker；HashAgg 无并行 partial（已支持增量分组/流式分区/多轮递归 spill 与有序流式 StreamAgg）、spill 默认关闭；Apply 单线程+反向依赖 planner | `distsql.rs`、`agg_hash_executor.rs`、`apply.rs` / TiDB `distsql.go`、`aggregate.go`、`join.go` | 引入 Chunk 流式算子接口；HashAgg 两阶段 partial agg + 磁盘 spill；Apply 并发 worker 与依赖解耦（builder 注入子计划）；**L–XL（2–4 周）**；需 ADR“执行器 Chunk/并行模型”。**部分修复（2027-01-01）**：Apply 子查询计划改由 `ExecutorBuilder` 注入 `SubqueryRunner`，`join/apply.rs` 不再直接依赖 `sealdb_planner::PlanBuilder`；IndexMerge 普通 union/intersection 流式回表（AU-014）、HashJoin 多轮递归 spill（AU-030）；有序 GROUP BY/标量聚合由 `StreamAggExec` 逐行消费并在组键变化时冲刷组（`open()` 不物化子输入、1024 行分批输出，`AggFunc: Send`，ROLLUP 回退 HashAgg）（AU-015）；CTE 执行计划改由 `ExecutorBuilder` 注入 `CteRunner`，`cte.rs` 不再直接依赖 `PlanBuilder`/`ExecutorBuilder`/`with_recursive_cte_scope`（AU-016） |
| **P1-S2** | AU-020, AU-021 | DDL 同步单锁、job 内存两态；ALGORITHM/LOCK 空操作、子分区剥离、CHECK 文本重解析 | `pkg/domain/domain.rs:63,145-152,617,933,1201-1245,1537-1566`；`pkg/ddl/{alter,partition,create_table}.rs` / TiDB `domain.go`、`ddl/*.go` | 先拆 `inner` 读写锁 + 持久化 job 表（最小可恢复）；再实现异步 owner/job 队列与多 schema state；不支持的 `ALGORITHM/LOCK` 组合严格报错；复用预解析表达式；**XL（1–2 月）**；需 ADR“DDL 在线变更/状态机”。**部分修复（2026-12-31，ADR-0016）**：成功 DDL job 历史持久化到 meta `DDLJobs` hash（上限 100、与 schema 同事务、重启/重载恢复、回滚一致）；删除 `fold_extract_year` 恢复 parser `Extract` lowering；EXCHANGE PARTITION CHECK 预编译后逐行求值；**再部分修复（2026-12-31，ADR-0017）**：`ALTER TABLE ALGORITHM` 按 TiDB `ResolveAlterTableSpec` 严格解析（`ADD INDEX/FOREIGN KEY/CHECK` 仅 `INPLACE`、其余 `INSTANT`，最后 spec 生效；可升级时 1846 warning，无法满足时 1846 error 且优先于 1146；`LOCK` 维持 TiDB 忽略）；**再部分修复（2026-12-31，ADR-0019）**：`Domain.inner` 由 `Mutex<Inner>` 改为 `RwLock<Inner>`（只读信息模式/快照/作业历史/自增只读/序列检查共享锁，DDL/allocator/事务写入独占）；失败 DDL 作业（`Cancelled`）随 `DDLJobs` 持久化（保留 TiDB 多对象 DROP 的部分执行语义）；**再部分修复（2026-12-31，ADR-0020）**：`Mutator` 持久化基线 + `pending_changes()`/`commit_changes()`，`Domain::persist_meta` 改为差量键写入（事务提交成功后推进基线，失败可重试），消除单次持久化全量 meta 重写；残余为同步单写者 DDL/异步 job state/owner/多 schema state/全量 meta 加载与文件锁/SUBPARTITION 等；**再部分修复（2026-12-31，ADR-0021）**：列默认值改为结构化 `ColumnDefault { text, is_expr }`，parser bridge 删除 `DEFAULT_EXPR_MARKER` 哨兵，DDL/执行器直接消费 `is_expr`，序列默认值识别仅匹配真实 `nextval(` 文本；**再部分修复（2027-01-01，ADR-0023）**：生成列表达式禁用函数/变量检查改为解析后的 AST 遍历，黑名单对齐 TiDB `IllegalFunctions4GeneratedColumns` 并识别 `@`/`@@` 变量、子查询、聚合、行值（3764）、窗口函数（3593），自增列引用校验改用 `referenced_columns()`，`ADD COLUMN` 复用已解析 AST |
| **P1-S2** | AU-025 | Parser 桥接 88 个生产 `rewrite_*`（+1 测试，含辅助）+ 16 个显式 `SHOW_*_SCHEMA` 伪 schema 常量 + 2 块 16 个 thread_local 状态（12 个 `PENDING_*`） | `pkg/parser/sqlparser_bridge/lower.rs`（25,778 行） / TiDB `pkg/parser/parser.y` | 短期收敛 `rewrite_*` 为结构化前处理、移除 thread_local 改显式 `ParseContext`；长期评估语法扩展（sqlparser 自定义 dialect/grammar）而非字符串补丁；**XL（1–2 月）**；需 ADR“解析器演进路线”。**部分修复（2026-12-31，ADR-0018）**：`lower.rs` 2 块 16 个 thread_local 槽位收敛为显式 `ParseContext`（15 个活跃字段，删除无消费者的 `PENDING_CREATE_CHECKS`），改写/降级/会话/预编译路径显式传递上下文并补隔离单测；ADR-0018 给出阶段 2 结构化前处理与阶段 3 dialect/grammar 评估路线；**再部分修复（2026-12-31，ADR-0022）**：`parser.rs` 8 组会话模式 `thread_local!`（`HIGH_NOT_PRECEDENCE`/`ORACLE`/零日期/绑定宽松解析/`PRESERVE_IN_LIST`/客户端字符集/`ANSI_QUOTES`）全部迁入 `ParseContext`，`ShowExec` 改读执行期 `sql_mode_flag("ANSI_QUOTES")`；残余为 88 个 `rewrite_*` 与伪 schema/占位协议 |
| **P1-S2** | AU-031 | 服务器不校验密码、固定 scramble、`;` 截断字符串、参数回填 SQL 文本、无连接上限 | `pkg/server/conn.rs:164-181,302-363,585-640`；`server.rs:132-155` / TiDB `pkg/server/{conn,server}.go` | 实现 native/shared password 校验（接入 privilege 认证后端）；解析器切分多语句；参数化执行（直接绑定 `Datum`）；连接上限/优雅 drain/补 `VERSION()` 等函数；**M–L（1 周）**；需 ADR“认证/协议安全基线” |
| **P1-S2/E5** | AU-033 | `MemStorage` 每事务全量快照 clone + 全局锁，实测 33×/140× 性能悬崖 | `pkg/kv/mem.rs:79-99,105,132,800` / TiKV MVCC 快照读 | 用 Arc 不可变有序树 / 版本链 + 迭代器快照（或 RwLock + copy-on-write）替代整库 clone；只读事务不再复制数据；补并发基准门禁；**M（3–5 天）**；需 ADR“内存 KV 快照与并发模型” |
| **P2-S2** | AU-035 | `IMPORT INTO … FROM …` 仅做选项/错误码校验，合法语句直接返回空结果（无 importer 后端），不读取/写入任何数据 | `pkg/session/session.rs:1831-1884,2032-2036`；`pkg/session/import_into.rs:1-5` / TiDB `pkg/executor/import.go` + `pkg/util/importer` | 接入真实文件读取/事务提交导入链路；若暂未实现应返回 `ER_NOT_SUPPORTED_YET`，避免“成功但零导入”；**M（3–5 天）**。**已修复（2026-12-30）**：本地 CSV 真实导入（列映射/`@var` 跳过/分区/自定义分隔符与引号/`\N`）、13 列 job-info 结果、空文件/非空表/缺文件预检错误 8173/8160/8158；`SET`/`DETACHED`/云存储/远端/Parquet/SQL/压缩显式返回 1235 |

### 5.4 去模拟化总路线（按优先级）

1. **第 1 步（已完成 2026-12-29，ADR-0008）**：已移除 Session 4 个拦截器与 explain schema/文本门控（AU-001/002/018），清理内嵌 1.2MB 数据出生产二进制；夹具迁入 `tests/integrationtest/src/fixtures/` 并经 `test-hooks` 扩展点安装；CI 新增 `project/scripts/audit_gate.py`（`db_gates=0 schema_const_gates=0 include_str_files=0`）；memory 255/255 与全 workspace 单测通过；“行为对齐轴”证据已恢复可信。
2. **第 2 步（短期性能/正确性，P1，部分完成）**：`MemStorage` 全量 clone 已修复（AU-033，ADR-0009，消除 profile 79% 热点）；认证/多语句/参数化已修复（AU-031，ADR-0010）；`VERSION()` 等函数覆盖已修复（AU-034）；HAVING 下推规则的 EXPLAIN 文本基数解析与展示驱动排序已移除（AU-029，ADR-0011，改用共享伪统计模型 + `SelectStmt.group_by` 结构 + 渲染器负责展示顺序；memory 255/255 通过）。**部分推进（2027-01-01，AU-019 性能面）**：每语句固定开销收口——`Session::execute_one_inner` 仅当语句实际读取 `session_variables`/`global_variables`（`stmt_reads_sysvar_tables` 遍历语句与子查询表引用）才解析并发布 256 个线程局部系统变量；`tidb_isolation_read_engines` 改由 `THREAD_ISOLATION_READ_ENGINES` 专用槽位 O(1) 发布/读取；`show_variable_kind`/`show_variable_default` 改 `OnceLock<HashMap>` O(1) 索引；`Domain::with_global_vars` 零拷贝读取全局 sysvar 与 `Cow` 小写键免分配；fmt/clippy/workspace 单测/memory 255/255 与 `audit_gate.py` 通过。**再部分推进（2027-01-01，AU-019 内部标记）**：`__sealdb_stale_txn` 从 `sysvar_overrides` 迁入 `Session.stale_txn` 专用字段，`begin_was_stale` 与 `BEGIN`/`COMMIT`/`ROLLBACK` 直接读写，内部标记不再出现在用户可见系统变量映射中。**已修复（2026-12-30）**：合成函数/内部协议命名空间收敛（AU-008）——新增 `pkg/parser/ast/internal.rs` 合成函数注册表（`REWRITER_FUNCTIONS`/`LOWERING_FUNCTIONS`/`FOLD_BARRIERS`），parser bridge 在 `parse_sql`/`parse_expr` 前置与 `lower_function` 双重拒绝用户直调内部函数并返回 TiDB 兼容 1305 `ER_UNKNOWN_FUNCTION`；`FuncCallExpr::restore` 补齐 `TRIM(... FROM ...)`、`LIKE ... ESCAPE`、`CHAR(... USING ...)`、`INTERVAL`、`@v`、`@v := expr` 还原；evaluator/session/executor 改用注册表常量，常量折叠改用 `is_fold_barrier`/`is_interval_function`；parser 91/91、planner 70/70、expression 28/28、session 139/139、executor/ddl 与 memory 255/255 测试通过，fmt/clippy/audit_gate 通过。**部分推进（2026-12-30，ADR-0014）**：新增 `pkg/planner/core/explain_marker.rs` 作为 EXPLAIN-only 标记协议唯一定义（`ExplainMarkerKind` 19 变体 + `parse`/`marker_text`/`is_explain_marker`/`is_keep_order_marker`），`executor/builder.rs`、`explain.rs`、`planbuilder.rs` 删除各自硬编码前缀表并委托共享类型化分类；ADR-0014 记录“计划层不承载展示字段”决策与按家族增量外移路线（HashJoin `__NOT_IN__`/`__SEALDB_IN_REWRITE__`/半连接文本 → `Selection.filter` 展示哨兵 → `pushed` 标记家族 → 展示字段/`StarOrderProjection`/`Serialize`）。**已推进（2026-12-30，ADR-0014 第二批 c）**：`SemiSpec`/shaped `HashJoin`/`MergeJoin` 的 `on` 展示 Bytes 外移到 `join_info`/`info` 结构字段，`on` 仅保留可执行谓词或布尔占位；`explain.rs` quantified join 基数改读 `join_info`；`sealdb-planner` 73/73、index_merge 套件与 memory 255/255 通过。**已推进（2026-12-30，ADR-0014 第三批 a）**：`PhysicalPlan::IndexLookUpReader` 新增 `ExplainMeta { prefix_index }` 结构化展示侧车，`PREFIX_INDEX|` pushed 哨兵迁出执行字段，`ExplainMarkerKind` 删除 `PrefixIndex` 变体（18 变体）；`mark_prefix_lookup`/`explain.rs` 直接读写结构化字段。**已推进（2026-12-30，ADR-0014 第三批 b）**：shaped `Apply.filter` 的 `apply`/`apply_info` Bytes 展示哨兵改为真值占位（`info` 承载文案），3 处 shaped `HashJoin.on` 展示 Bytes 迁入 `join_info`。**剩余****已推进（2026-12-30，ADR-0014 第三批 c）**：`IndexReader` 新增 `ExplainMeta` 侧车，`COP_LIMIT|`/`COP_LIMIT_SEL|` pushed 哨兵迁入 `CopLimitMeta`（`Limit`/`Selection`），`explain_marker` 删除两个对应变体；**已推进（2026-12-30，ADR-0014 第三批 d）**：`KEEP_ORDER_PARTIAL|` 从 `IndexLookUpReader.pushed` 迁入 `explain_meta.partial_order`；**已推进（2026-12-30，ADR-0014 第三批 e）**：`TID_SEL|`/`TID_SEL_INFO|` 从 `IndexReader.pushed` 迁入 `explain_meta.tid_sel`/`tid_sel_info`，`explain_marker` 删除 `KeepOrderPartial`/`TidSel`/`TidSelInfo` 变体（现 13 变体）。**已推进（2026-12-30，ADR-0014 第三批 f）**：`KEEP_ORDER*`/`KEEP_ORDER_SEL|…` 从 `IndexReader.pushed`/`IndexLookUpReader.pushed` 迁入 `ExplainMeta.keep_order`（`KeepOrderMeta { pseudo, desc, selection }`），执行器/EXPLAIN/窗口/shaped 夹具改读结构字段，`explain_marker` 删除 5 个 keep-order 变体（现 8 变体）。**已推进（2026-12-30，ADR-0014 第三批 g）**：`PhysicalPlan::TableReader` 新增 `ExplainMeta` 侧车与 `PartialSelMeta { missing, selection }`，`PARTIAL_SEL\|…` 标记从 `pushed` 迁入 `explain_meta.partial_sel`，`explain_marker` 删除 `PartialSel` 变体（现 7 变体）。**已推进（2026-12-30，ADR-0014 第三批 h）**：`PhysicalPlan::TableReader`/`IndexReader` 的 `FILTER_EST\|…` 标记从 `pushed` 迁入 `ExplainMeta.filter_est`（`FilterEstMeta { selection_est, scan_rows, selection }`），EXPLAIN/access/DOT/`est_rows` 与 shaped 夹具改读结构字段，`explain_marker` 删除 `FilterEst` 变体（现 6 变体）。**已推进（2026-12-30，ADR-0014 第三批 i）**：`MINMAX_SEL\|…`/`MINMAX_TOPN\|…`/`TOPN_PUSH\|…` 从 `TableReader.pushed` 迁入 `ExplainMeta.topn_push`（`TopnPushMeta`），EXPLAIN/access/union TopN 判定改读结构字段，`explain_marker` 删除三个变体（现 3 变体）。**已推进（2026-12-30，ADR-0014 第三批 j）**：`RANGE:`/`RANGE_PSEUDO:`/`RANGE_SEL\|…`/`COP_PROJ_SEL\|…` 从 `TableReader`/`IndexReader`/`IndexLookUpReader.pushed` 迁入 `ExplainMeta.range`（`RangeMeta`）与 `ExplainMeta.cop_proj_sel`（`CopProjSelMeta`），EXPLAIN/access/`est_rows`/shaped 夹具改读结构字段，`explain_marker` 删除 `RangeSel`/`CopProjSel` 变体（现 1 变体：`CopProj`）。**已推进（2026-12-30，ADR-0014 第三批 k）**：`DATA_LIMIT_SEL\|…`/`HYPO_MPP_TIFLASH` 从 `TableReader.pushed` 迁入 `ExplainMeta.data_limit_sel`（`DataLimitSelMeta`）与 `ExplainMeta.hypo_mpp_tiflash`，EXPLAIN 渲染改读结构字段。**已推进（2026-12-30，ADR-0014 第三批 l）**：`PROBE_LIMIT|offset|count|sel` 不再编码进 `IndexLookUpReader.probe_selection_info`，改由 `ExplainMeta.probe_limit`（`ProbeLimitMeta`）承载，残余 probe Selection 原样留在 `probe_selection_info`，EXPLAIN 渲染与 `push_index_lookup_pushdown_cop` 改读结构字段。**已推进（2026-12-30，ADR-0014 第三批 m）**：`COP_PROJ|…` 不再写入包装 `Projection.exprs`，改由底层 reader 的 `ExplainMeta.cop_projection` 承载，EXPLAIN walker/UNION 基数判定/access 标签改读结构字段，`ExplainMarkerKind` 标记目录归零。**已推进（2026-12-30，ADR-0014 第三批 n）**：`__NOT_IN__` 不再作为 `Bytes` 哨兵写入 `SemiSpec.on`，改由 `SemiSpec.not_in` 标志驱动 ANAJ/非空简化，删除 `NOT_IN_MARKER` 及 EXPLAIN 遗留过滤分支。**已推进（2026-12-30，ADR-0014 第四批 a）**：`ExplainMeta.info` 接管 `InfoSchema.pushed`/`NullAwareAntiJoin.info`/`RowProjection.info`/`KeyProjection.exprs` 展示文本，`InfoSchema.skip_rows` 结构化并由执行器消费，`Serialize` 不再暴露这些展示字段。**已推进（2026-12-30，ADR-0014 第四批 b）**：`DistinctUnion`/`Window`/`Shuffle` 的展示 `info` 迁入 `ExplainMeta.info`。**已推进（2026-12-30，ADR-0014 第四批 c）**：`IndexJoin`/`UnionScan`/`SelectLock` 的展示 `info` 迁入 `ExplainMeta.info`。**已推进（2026-12-30，ADR-0014 第四批 d）**：`HashAgg`/`StreamAgg` 的展示 `info`/`cop_info` 迁入 `ExplainMeta.info`/`ExplainMeta.cop_info`。**已推进（2026-12-30，ADR-0014 第四批 e）**：`MergeJoin`/`Apply` 的展示 `info` 迁入 `ExplainMeta.info`（`Apply` 的 shaped DML 标记同侧车，`Serialize` 不再暴露）。**已推进（2026-12-30，ADR-0014 第四批 f）**：`Sort`/`TopN` 的 `by_info` 迁入 `ExplainMeta.info`，执行器/EXPLAIN/规则重建与 shaped 夹具改读侧车，`Serialize` 不再暴露 `by_info`。**已推进（2026-12-31，ADR-0014 第四批 g）**：新增 `ApplyForm` 枚举与 `ExplainMeta.apply_form`（lateral inner/semi/quantified-other-cond），`Apply` 形态判定从 `explain_meta.info` 文本匹配迁到结构化字段，`planbuilder`/`rule_semi_join`/`rule_predicate_push_down`/`explain`/`executor::builder` 同步迁移。**已推进（2026-12-31，ADR-0014 第四批 h）**：删除展示专用变体 `StarOrderProjection`，`ExplainMeta` 新增 `hidden: bool`，列重排投影收敛为标准 `Projection` + 隐藏侧车（EXPLAIN 透明渲染子计划、`Serialize` 不暴露）；全部 `Projection` 构造/重建点补齐并透传 `explain_meta`。**已推进（2026-12-31，ADR-0014 第四批 i）**：`TableReader.stats_pseudo` 迁入 `ExplainMeta.stats_pseudo`，`Serialize` 不再输出该展示字段，planner/规则/EXPLAIN/shaped 夹具读写与模式匹配同步迁移。**已推进（2026-12-31，ADR-0014 第四批 j）**：`TableReader.filter_est` 迁入 `ExplainMeta.filtered_est`（与手算 cop Selection 的 `filter_est` 分离），`Serialize` 不再输出该展示字段，planner/规则/EXPLAIN/shaped 夹具同步迁移。**已推进（2026-12-31，ADR-0014 第四批 k）**：`TableReader`/`IndexLookUpReader`/`IndexReader`/`IndexMerge` 的 `partition_access` 迁入 `ExplainMeta.partition_access`（`IndexMerge` 补齐侧车），`Serialize` 不再输出该展示字段，planner/规则/EXPLAIN/shaped 夹具同步迁移。**部分推进（2026-12-31，ADR-0014 第四批 l）**：`TableReader.data_limit` 迁入 `ExplainMeta.data_limit`（`Serialize` 不再输出），`planbuilder`/`rule_*`/`explain`/`executor::builder` 与 shaped 夹具统一改为读写侧车或从侧车推导推送 Limit。**部分推进（2026-12-31，ADR-0014 第四批 m）**：`TableReader.range_scan` 迁入 `ExplainMeta.range_scan`（`Serialize` 不再输出），planner/规则/EXPLAIN/executor/session 计划缓存与 shaped 夹具统一改为读写侧车。**部分推进（2026-12-31，ADR-0014 第四批 n）**：`IndexReader`/`IndexLookUpReader` 的 `range_scan: Option<IndexScanRange>` 迁入 `ExplainMeta.index_range_scan`（`Serialize` 不再输出），`planbuilder`/`rule_*`/`window`/`explain`/`executor::builder`/`session` 计划缓存与 shaped 夹具统一改为读写侧车。**剩余**：**部分推进（2026-12-31，ADR-0014 第四批 o）**：`IndexMergePath` 的 `range`/`index_columns`/`keep_order`/`desc`/`limit`/`topn`/`tid_selection`/`selection_est`/`table_scan_pseudo` 迁入 `ExplainMeta.index_merge_paths`（与执行 `paths` 同序对齐，`Serialize` 不再输出），planner 内部以 `IndexMergeArm` 规划后拆分，`rule_predicate_push_down` 透传完整侧车，EXPLAIN/session 改读侧车。**部分推进（2026-12-31，ADR-0014 第四批 p）**：shaped reader 的 `pushed` Bytes 展示文本迁入 `ExplainMeta.cop_selection_info`，删除 `bytes_info`/`pushed_is_bytes_info`/`bytes_marker` 及 `explain_marker` 兼容垫片，`executor/builder` 删除 `is_explain_marker`、`rule_having_push_down` 删除 `is_reader_marker`，`pushed` 仅保留真实可求值谓词。**部分推进（2026-12-31，ADR-0014 第四批 q）**：`Selection.filter_info` 迁入 `ExplainMeta.info`（`Selection` 新增侧车且 `Serialize` 不再暴露展示字段），全部 Selection 构造/重建点与 shaped 夹具统一透传 `explain_meta`，EXPLAIN 渲染与 `set_filter_est` 改读/克隆侧车。**部分推进（2026-12-31，ADR-0014 第四批 r）**：`PointGet.handle_unsigned`/`global_index`/`common_handle` 与 `BatchPointGet.global_index`/`common_handle` 迁入 `ExplainMeta`（两变体新增 `#[serde(skip)] explain_meta`，`Serialize` 不再输出展示字段），`planbuilder`/`rule_predicate_push_down`/`explain` 改为读写/透传侧车。**部分推进（2026-12-31，ADR-0014 第四批 s）**：`TableReader`/`IndexLookUpReader`/`IndexReader` 的展示字段 `partition_names` 迁入 `ExplainMeta.partition_names`（executor 只用 `partitions` ids；`PointGet`/`BatchPointGet` 执行字段保留），`planbuilder`/`rule_*`/`window`/`explain` 与 shaped 夹具改为读写/透传侧车。**部分推进（2026-12-31，ADR-0014 第四批 t）**：`MergeJoin.left_key`/`right_key` 展示标签迁入 `ExplainMeta.merge_left_key`/`merge_right_key`（`Serialize` 不再输出），构造/规则透传/EXPLAIN 与 shaped 夹具同步迁移。**剩余**：`PhysicalPlan` 其余残余展示字段（reader `index_columns`、`Selection.est_rows` 等）与 AU-013② 执行器重推索引范围。
3. **第 3 步（执行器/优化器，P1，部分完成）**：RBO-only 决策已落地（AU-003，ADR-0012：`planbuilder` 移除 28 处丢弃结果的 `maybe_optimize("select")` 调用，`optimize.rs` 删除 `maybe_optimize`/`cascades_enabled` 与 `SEALDB_CASCADES` env 读取，`pkg/planner/cascades` 改为 `cfg(test)`/`cascades-scaffold` feature 编译门控的 reference scaffold，默认构建不导出假入口；`sealdb-planner` 65/65、clippy、memory 255/255 通过）。统计持久化分表化已落地（AU-022，ADR-0013：每表 KV 键 `mtabstats:<db>\0<table>` + dirty/removed 增量队列单事务提交，旧 `mstats` 快照启动时一次性迁移删除；`tidb_analyze_version` 由域级 `AtomicU64` 改为按线程发布的会话变量；删除 `SEALDB_DEBUG_EST` 热路径 env 读取）。**部分完成**：HashJoin 等值路径 probe 流式化（AU-030 部分：仅物化 build 侧、按 probe chunk 输出、删除热路径 `SEALDB_DBG_JOIN`；剩余并行 probe/多轮 spill/full outer/merge-index join 执行器）；HashAgg 增量分组/流式分区/多轮递归 spill 与字节分组键、有序流式 StreamAgg（`open()` 不物化子输入、组键切换即冲刷、1024 行分批输出，AU-015 部分）；Apply（NestedLoop/Lateral）按外层 chunk 流式输出、子查询计划改由 `ExecutorBuilder` 注入 `SubqueryRunner`（`join/apply.rs` 移除 `PlanBuilder` 直接依赖）并删除 `SEALDB_DEBUG_SUBQ`，CTE 执行计划同样改由 `ExecutorBuilder` 注入 `CteRunner`（`cte.rs` 移除 `PlanBuilder`/`ExecutorBuilder`/`with_recursive_cte_scope` 直接依赖，递归臂经 runner 传递行估算 scope）（AU-016 部分）；IndexLookUp 无序 batch-probe 路径流式回表（`open()` 只排序 handle、`next()` 按 1,024 行分批回表/过滤输出），两执行器物化路径按 1,024 行分批产出 Chunk，并删除 `SEALDB_IM_DEBUG`（AU-014 部分）。`IMPORT INTO` 已从静默 no-op 改为本地 CSV 真实导入（列映射/`@var`/分区/自定义分隔符与引号/`\N`、13 列 job-info 结果、预检 8158/8160/8173；未实现格式与模式显式返回 1235，AU-035 已修复）。**已修复（2026-12-30）**：统计类 SHOW 去模拟化（AU-017）——`SHOW TABLE STATUS` 改用 `sealdb_infoschema::tables::estimate_row_lengths` 读取统计元数据（不再全表扫描），`ADMIN SHOW DDL JOBS` 优先读表统计；`Table` 新增 `updated_at` 并由 `ANALYZE TABLE`/`LOAD STATS` 记录，`SHOW STATS_HISTOGRAMS` 输出真实 `Update_time`、`Avg_col_size`（TiDB `cardinality.AvgColSize`）、`Hist_mem_usage`（`EmptyHistogramSize`+`EmptyBucketSize`+编码边界载荷）、`Topn_mem_usage` 与 `Cms_mem_usage`（`depth*width*4`）；`AnalyzeExec` 按 row value 编码宽度累计全局与分区 `tot_col_size`；统计/分析/EXPLAIN 统计集成套件、**已修复（2026-12-30）**：cop 可下推能力表镜像（AU-010）——新增 `pkg/planner/core/cop_pushdown.rs`，以 TiDB `pkg/expression/infer_pushdown.go` `scalarExprSupportedByTiKV` 闭集白名单替代原黑名单，`function_pushable` 处理 `round`（仅 ≤1 参）、`rand`（仅非恒定 seed / `RandWithSeedFirstGen`）、`conv`（拒绝 bit/enum 字面量 cast）及透明包装/否定谓词；`cop_pushable` 对白名单外函数默认留在 TiDB 侧；planner 69/69、memory 255/255、fmt/clippy/audit_gate 通过。**剩余**：执行器 Chunk 流式化（覆盖索引/keep order/merge order/`order_by`/common-handle 排序与 IndexMerge 有序/嵌入 limit/`table_range` 路径仍全量物化；IndexMerge 普通 union/intersection 已改为 `MergeProbeStream` 分批流式回表，新增 `test_index_merge_streams_probe_rows`；HashJoin spill 已改为多轮递归分区，新增 `test_hash_join_recursive_spill_with_duplicates`）+ HashAgg 并行 partial/StreamAgg + Apply 并行/去 planner 反向依赖 + DistSQL 并行（IndexMerge intersection 已实现：`IndexMergeExecutor` 按 `PhysicalPlan::IndexMerge.intersection` 对各 partial path handle 集合求交、应用 arm `residual_selection`，clustered-handle arm 交集走整表谓词过滤，新增 session 单测；残余并行 worker、full outer 与 Merge/Index/NL Join 执行器）（AU-014/015/016/030）。**已修复（2026-12-30）**：热路径调试/行为环境变量清理（AU-007）——删除 `pkg` 生产代码全部 `SEALDB_DEBUG_*`/`SEALDB_DBG_*`/`SEALDB_*_DEBUG` 热路径 `std::env` 读取与 stderr 调试输出（`planbuilder`/`explain`/`access_range`/`rule_predicate_push_down`/`rule_semi_join`/`rule_constant_fold`、`executor/{builder,sort}`、`expression/{evaluator,memquota}`、`ddl/partition`、`session`、`store/copr/pd`、`parser/sqlparser_bridge/lower`），并移除 `SEALDB_NO_TEMPBAIL`/`SEALDB_NO_RESIDSPLIT`/`SEALDB_NO_GATE`（AU-006 修复）、`SEALDB_NO_IMWARN`、`SEALDB_NO_FOLD_PRUNE`（AU-011 修复，裁剪恢复 `before = conjuncts.len()`）与 `SEALDB_NO_COPEXT`（AU-010 部分）；`rg` 校验 `pkg` 零命中，fmt/clippy/workspace 单测/memory 255/255 与 `audit_gate.py` 通过。
4. **第 4 步（架构级，P1，部分完成）**：**已修复（2026-12-31，ADR-0015）**：分布式 Cop/MPP 范围收敛（AU-012）——默认本地 KV 扫描书面定为单机执行模型；`SEALDB_USE_COP_RPC=1` 走真实 Region 路由 RPC，row handle 改为从 `rows_meta` 解码（缺失/数量不匹配报错）；远程失败直接传播、不静默回退；每 range 最多重试 3 次并重新解析 Region leader；JSON 列显式 1235；`SEALDB_USE_BATCH_COP`/`SEALDB_USE_MPP` 显式返回 `ER_NOT_SUPPORTED_YET`（1235），执行器不再调用 MPP/BatchCop 模拟路径；store 单测、fmt/clippy/memory 255/255 与 audit_gate 通过。**部分推进（2026-12-31，ADR-0016）**：AU-020/AU-021 最小闭环——成功 DDL job 历史随 meta 持久化、重启/重载恢复、job id 递增、显式事务回滚一致；删除 `fold_extract_year` 改走 parser `Extract` lowering；EXCHANGE PARTITION CHECK 表达式每表预编译后逐行求值；`ddl_job_history_tests` 与 `ddl/db_partition` 等套件通过。**再部分推进（2026-12-31，ADR-0017）**：`ALTER TABLE ALGORITHM` 严格解析契约（TiDB `ResolveAlterTableSpec` 对齐的 1846 error/warning、`LOCK` 忽略、session `SHOW WARNINGS` 汇总），补 `sealdb-ddl`/`sealdb-session` 单测。**再部分推进（2026-12-31，ADR-0018）**：AU-025 移除 `lower.rs` 2 块 16 个 thread_local 槽位，改为显式 `ParseContext` 贯穿改写/降级/会话/预编译路径并补隔离单测，ADR 固化解析器演进阶段路线。**再部分推进（2026-12-31，ADR-0019）**：`Domain.inner` 拆为 `RwLock<Inner>`（只读路径并发，写路径仍单锁）；失败 DDL 作业持久化（保留 TiDB 失败 DROP 部分执行语义）。**再部分推进（2026-12-31，ADR-0020）**：`Mutator` 持久化基线 + `pending_changes()`/`commit_changes()`，`Domain::persist_meta` 只写差量键（提交成功后推进基线）。**再部分推进（2026-12-31，ADR-0021）**：AU-004/AU-021 列默认值哨兵消除——`ColumnDefault { text, is_expr }` 替代 `Option<String>`，删除 `DEFAULT_EXPR_MARKER`（`__sealdb_default_expr__`），DDL/执行器直接消费 `is_expr`，`restore()` 按标记补括号，新增结构化默认值单测。**再部分推进（2026-12-31，ADR-0022）**：AU-025 阶段 2——`parser.rs` 8 组会话模式 `thread_local!` 迁入显式 `ParseContext`，`ShowExec` 的 `ANSI_QUOTES` 改读执行期 SQL mode，会话/binding 解析显式配置上下文并补隔离单测，`pkg/parser` 清零解析线程局部状态。**再部分推进（2027-01-01，ADR-0023）**：AU-021 生成列禁用函数/变量校验改为 AST 遍历——先 `parse_expr` 一次，按 TiDB `illegalFunctionChecker` 检查扩展黑名单、`@`/`@@` 变量、子查询、聚合、行值（3764）、窗口（3593）、数组 CAST 与参数个数；自增列引用改用 `referenced_columns()`，`ADD COLUMN` 复用已解析 AST，并补“列名/字符串含函数词不误报”单测。**再部分推进（2027-01-01，ADR-0024）**：AU-027 权限持久化去单 blob 全量写——新增按账号键 `mpriv:a:<user><host>` 与全局键 `mpriv:g`，`Manager` 维护持久化基线并计算 `pending_persist_changes()`（只写变更/删除键），`Domain::persist_privileges` 在 `privilege_persist` 锁内事务提交后推进基线，`load_privileges` 将旧 `mprivilege` 快照同事务迁移为分账号键并删除旧键，新增迁移/增量/重启恢复单测；fmt/clippy/workspace 单测/memory 255/255 与 `audit_gate.py` 通过。**再部分推进（2027-01-01，ADR-0025）**：AU-027 手写密码学原语消除——工作区新增 `sha1`/`md-5` crate，`privilege::sha1_digest`、`expression` 的 SHA-1 与 `meta::key_hash` 的手写 MD5 改为标准 RustCrypto 实现并补 MySQL 已知密码向量断言；fmt/clippy/workspace 单测/memory 255/255 与 `audit_gate.py` 通过。**再部分推进（2027-01-01，AU-019）**：`__sealdb_character_set__` 内部标记消除——新增 `SetCharacterSetStmt`/`Statement::SetCharacterSet` 专用 AST 节点，parser bridge `extract_misc_allowlist` 在语句起始捕获 `SET CHARACTER SET <charset>`（支持注释/引号）并降级为专用语句，会话改由 `apply_set_character_set` 处理并删除 `apply_set` 的私有赋值分支；新增 parser/session 单测（含旧标记普通未知变量 1235 断言）；fmt/clippy/workspace 单测/memory 255/255 与 `audit_gate.py` 通过。**再部分推进（2027-01-01，AU-019）**：`__sealdb_batch_where` 内部标记消除——`SelectStmt`/`UpdateStmt`/`DeleteStmt`/`InsertStmt` 新增显式条件覆盖 restore API（含 bind 路径），非事务 DML 拆分改为直接写入批处理 WHERE 条件，不再向 AST 注入标记列或做字符串替换；新增 parser 单测，fmt/clippy/workspace 单测/memory 255/255 与 `audit_gate.py` 通过。**再部分推进（2027-01-01，AU-019）**：`__sealdb_temporary` 合成 schema 消除——`InfoSchema.temp_tables` 改按真实 `(schema, table)` 覆盖并新增 `permanent_table_by_name`/`is_temp_table`/`without_temp_tables`，`TableName.permanent` 与 `CommonTableExpression.from_view` 标记视图表体，视图命中临时表遮蔽时保留 CTE，planner 对视图 CTE 隐藏临时表，executor `table_info_for_ref` 统一按引用选择永久/临时目录，删除 `TEMP_TABLE_SCHEMA`/`rewrite_temp_table_refs` 与 `show`/`alter`/`explain` 合成 schema 分支；新增 infoschema 单测与临时表套件通过，**再部分推进（2027-01-01，AU-019）**：`__sealdb_corr_agg_` 内部标记消除——删除前缀判定协议，`SelectField.hidden` 与 `ColumnNameExpr.corr_agg_placeholder` 结构化标记隐藏聚合字段/占位引用，`ExprNode::has_corr_agg_placeholder()` 供 planner 关联子查询检查；重写上下文记录隐藏别名并避免用户别名冲突，会话按别名集合剥离结果列；新增 `correlated_aggregate_hidden_columns_are_structured` 单测，fmt/clippy/workspace 单测/memory 255/255 与 `audit_gate.py` 通过。**再部分推进（2027-01-01，AU-019/AU-025）**：`__sealdb_into_outfile` 内部标记消除——`SelectStmt` 新增 `into_outfile` 结构化标志，`rewrite_into_outfile` 剥离 `INTO OUTFILE|DUMPFILE` 后直接返回布尔值（不再包派生表注入标记别名），`parse_sql` 将标志落到顶层 SELECT 或 SET 操作首臂，会话 `check_privilege` 按结构化标志统一检查全局 `FILE`；同时补齐 `Statement::SetOpr` 所有分支的表级/列级/视图级与 `CLUSTER_*` CONFIG/PROCESS 鉴权（对齐 TiDB `buildSetOpr`）。**再部分推进（2027-01-01，AU-019/AU-025）**：`__sealdb_zerofill__`/`__sealdb_binary_attr__` 列属性注释标记消除——`ColumnDef`/`ChangeColumn`/`ModifyColumn` 新增 `zerofill`/`binary_attr` 结构化字段，lowering 从注释标记解析并过滤，DDL 改为消费结构化标志（`BINARY` 按 charset `_bin` 覆盖排序规则、`ZEROFILL` 置 unsigned+zerofill flag），`rewrite_binary_column_attribute` 扩展到 `ALTER TABLE` 列定义。**再部分推进（2027-01-01，AU-019/AU-025）**：`__sealdb_asof:` 过期读别名标记消除——新增 `TiDBDialect` 包装 `MySqlDialect` 开启 sqlparser table versioning（保持 MySQL `dialect_of!` 路径），`rewrite_as_of_timestamp` 将 `FROM t AS OF TIMESTAMP <expr>` 改写为原生 `TIMESTAMP AS OF <expr>`，lowering 直接从 `TableVersion::TimestampAsOf` 写入 `TableName::as_of_ts`，`ParseContext.pending_as_of_count` 只放行改写产生子句并拒绝用户直写版本子句。剩余：异步 DDL/job state/owner 与多 schema state、DDL 写路径单写者、全量 meta 加载/文件锁、SUBPARTITION 剥离/REORG 同步/CTAS 类型推导重复（AU-020/021）、parser 88 个 `rewrite_*`/伪 schema 与占位协议（AU-025）、权限无 SQL 事务内可见性/线程局部用户/插件白名单手写密码学（AU-027 残余）。
5. **持续项**：补齐缺失子系统（§6）；每次修复将 `audit/ledger.md` 状态从 `open` 推进到 `fixed` 并保留回归证据。

**ADR-0014 收口（2026-12-31，第四批 aa/ab）**：`PhysicalPlan` 最后的展示字段 `HashJoin.join_info` 迁入 `ExplainMeta.info`；AU-013② 执行器范围重推收口——新增执行态 `IndexSeekRange` 与 `IndexReader`/`IndexLookUpReader.seek_ranges`，由 `planbuilder::stamp_index_seek_ranges` 预计算，`executor/builder.rs` 删除 `select_with_join_on_filters`/`index_access`/`foreign_collation_conflict` 并直接消费计划范围。fmt/clippy、单元测试（70/30/139）、memory 255/255、`audit_gate.py` 均通过。

---

## 6. 范围缺口与延后项

### 6.1 TiDB 存在但 SealDB 未移植/极薄（基线 §2.1）

- **整包缺失**：`pkg/disttask`（59 文件 / 14,593 行）、`pkg/lightning`（92 / 37,780）、`pkg/ttl`（20 / 7,241）、`pkg/timer`（13 / 3,994）、`pkg/resourcegroup`（6 / 1,974）、`pkg/resourcemanager`（14 / 1,517）、`pkg/owner`（2 / 944）、`pkg/autoid_service`（611）、`pkg/metrics`（25 / 3,654）、`pkg/telemetry`（1,046）、`pkg/plugin`（1,137）、`pkg/extension`（1,034）、`pkg/structure`（963）、`pkg/keyspace`（71）、`pkg/lock`（198）、`pkg/param`（32）、`pkg/errctx`（266）、`pkg/testkit`（2,901）、`cmd/{benchdb,benchkv,benchraw,ddltest,importer,mirror,pluginpkg}` 等。
- **极薄包**：`pkg/sessionctx`（4 行 vs 15,922）、`pkg/table`（1 行 vs 9,578）、`pkg/distsql`（78 行 vs 2,480）、`pkg/util`（3,117 vs 82,359）。
- **功能缺口**：无 `util/ranger` 独立包（AU-009）；无完整 TiKV/PD/Region/2PC/TSO 集群实现（AU-012/020）；`CLUSTER_*`/指标表运行时为空（AU-023）；统计无 CMSketch/相关性（AU-022 分表持久化/会话变量/调试 env 已修复）；权限认证无 LDAP/token 后端（AU-027）；BRIE S3 仅最小 SigV4 GET/PUT（AU-024）；`IMPORT INTO` 已实现本地 CSV 同步导入（AU-035 修复：列映射/`@var`/分区/自定义 CSV 选项/预检 8158/8160/8173/13 列 job-info），仍无 lightning/disttask 并行与断点续传、压缩/Parquet/SQL/云存储/远端 URI/`DETACHED` 任务表（未实现分支显式返回 1235）；BR/dumpling 等周边工具未覆盖。
- manifest 22 个 `stub` 已全部闭环归类（见 `audit/gaps.md` §5），不构成未审计范围缺口。

### 6.2 环境/范围限制（无法在当前环境验证）

1. **真实 TiKV/PD 集群行为**（Region 路由、2PC、TSO、MPP 跨节点、failpoint）：仅静态审计（AU-012/020/022）；默认 `--store memory`。
2. **TPC-H 22 查询真实数据对比**：仓库 `tests/integrationtest/s/tpch_stats` 仅含统计元数据 JSON，无行数据且环境无 `dbgen`；本轮以统一语料（点查/范围/聚合/分组/排序/Join/子查询/写/并发）替代（§4）。后续准备 SF0.1–SF1 数据并 `ANALYZE TABLE` 后复测。
3. **部署形态差异**：TiDB 参考实例为 Docker 内 unistore，SealDB 为 `--store memory`；均为单机内存型；非严格同存储引擎。
4. **跨数据格式互操作**：meta/stats/grant 为自定义 JSON/单 blob，非 TiDB protobuf/系统表格式，无法与 TiDB 数据目录互操作（设计限制，已标注）。
5. **未逐行覆盖分支**：除 45 个 >1000 行文件（100%）外，其余 257 个文件中 218 个在卡片/README 逐名引用；对剩余 84 个文件（15,076 生产行）按包/大小/风险加权精读 27 个 / 9,447 行（文件 32.1%，行覆盖 62.7%，明细见 `audit/gaps.md` §4），其余 57 个为小文件或 cascades/isolation 极小骨架；`pkg/util`、`pkg/store`、`pkg/tablecodec`、`pkg/bindinfo`、`pkg/sessiontxn` 等部分子模块为包级/间接验证，未逐函数对照。

---

## 7. 验收标准对照

| 验收项 | 状态 | 证据 |
|---|---|---|
| T1 每个包有包级结论卡，所有 >1000 行文件有对照卡 | ✅ | `audit/cards/**/README.md`（25 包，覆盖全部基线包）+ 45 个 >1000 行文件全部有卡片（Wave 1–4 + Phase 2 补全：`physical_plans.md`、`rule_having_push_down.md`、`hash_join_v1.md`） |
| 所有自动扫描命中的 S3/S4 启发式均已人工确认或排除，并登记账本 | ✅ | 见 `audit/gaps.md` §3/§5；`db_gates` 18、`schema_const_gates` 12、`explain_files` 8、`synth_files` 11、`env_files` 60、`include_str!` 5 全部确认；补充登记扫描器盲区 AU-018（现已由 `const *DB` 规则覆盖 4 处）；22 个 manifest stub 归并闭环 |
| 每条 P0/P1 都有 TiDB/SealDB 双行号证据与可复现验证方式 | ✅ | `audit/ledger.md` AU-001~AU-035 均含 SealDB `file:line` 与 TiDB 对照路径；P0/P1 修复表（§5.3）与各卡片含复现 `rg`/脚本命令；性能项附 `phase-4/benchmark-report.md` + 原始 JSON/profile |
| D1–D12 评分与“行为对齐 / 实现保真”双轴结论 | ✅ | §1 双轴结论 + §2 评分表 |
| 性能结论包含同环境 TiDB vs SealDB 对比数据与 profile 证据 | ✅ | §4；`phase-4/benchmark-report.md`、`tidb.json`、`sealdb.json`、`sealdb_point_sample.txt`、`sealdb_micro.log`；脚本 `project/scripts/perf_bench.py`（E5） |
| 最终报告明确 S0/S1/S2/S3/S4 分布、S3 面积、去模拟化优先级、修复路线图 | ✅ | §5.1 统计、§5.2 分布/面积、§5.3 P0/P1 修复表、§5.4 路线图 |

> 严格口径提示：§6.2 第 2 条 TPC-H 真实数据基准与 §6.2 第 5 条非大文件逐行覆盖属于已明示的范围限制，若验收要求这两项也实测完成，需要额外数据准备与专项精读排期。

---

## 附录：关键可复现命令

```bash
# 1) 自动扫描基线（需 TiDB 源码根目录）
python3 project/scripts/audit_scan.py --rust-root . --tidb-root /Users/wslu/work/github/db/pingcap/tidb \
  --json project/reports/rewrite-audit/phase-0/baseline.json \
  --md project/reports/rewrite-audit/phase-0/summary.md
python3 project/scripts/audit_priority.py --baseline project/reports/rewrite-audit/phase-0/baseline.json \
  --out-json project/reports/rewrite-audit/phase-1/priority.json \
  --out-md project/audit/priority-queue.md

# 2) S3 关键证据定位
rg -n "current_db_name|override_warnings|fn intercept\(|__sealdb|SEALDB_" pkg/planner/core/explain.rs pkg/session/*.rs | head

# 3) Phase 4 基准（TiDB 参考容器端口 4000；SealDB 需同 shell 启停）
python3 project/scripts/perf_bench.py --port 4000 --label tidb-v8.5.8 \
  --out project/reports/rewrite-audit/phase-4/tidb.json
cargo build --release --bin sealdb-server
target/release/sealdb-server --listen 127.0.0.1:4001 --store memory &
python3 project/scripts/perf_bench.py --port 4001 --label sealdb-v0.1.0 \
  --out project/reports/rewrite-audit/phase-4/sealdb.json
```
