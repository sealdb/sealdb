# Phase 3 T2/T3 缺口清单

> 对应 [rewrite-audit.md](../rewrite-audit.md) Phase 3 交付物。范围：statistics / infoschema / meta / domain / ddl / parser bridge / server / privilege / session。
> 量化基线：`reports/rewrite-audit/phase-0/baseline.json`（302 文件 / 312,949 行 / 296,300 生产行 / 7,165 函数 / 497 测试）。

## 1. 包级矩阵

| 包 | 生产行 | 对照状态 | S 级 | 主要缺口（TiDB 有、SealDB 无或降级） | 发现/卡片 |
|---|---:|---|---|---|---|
| `pkg/planner` | 119,341* | `simulated` | S2/S3 | 7 个 `explain_*.rs` + `explain.rs` golden 伪装（多 schema 门控，26 处 `current_db_name()`）；Cascades 骨架；ranger/统计估计简化；explain 展示字段混入计划与规则；`pushed` 文本标记 | AU-001/002/003/005/006/007/009/010/011/028/029 |
| `pkg/executor` | 38,191 | `simplified` | S2/S3 | 执行器全量物化（16/31）；HashAgg 无 partial/流式；HashJoin 仅内存、无 full/merge/index、非等值退化笛卡尔；Apply 单线程+反向依赖 planner；Cop/BatchCop/MPP 已按 ADR-0015 收敛（单机 KV 默认/Cop RPC opt-in/MPP 显式拒绝） | AU-012/013/014/015/016/017/030 |
| `pkg/expression` | 18,269 | `faithful`（局部 S2） | S1/S2 | 合成函数（`__sealdb_*`）与线程局部 collation；`SEALDB_DEBUG_*` env | AU-004/008/019 |
| `pkg/session` | 37,681 | `simulated` | S2/S3 | 4 个 golden 拦截器 + 1.19MB 内嵌数据；34k 行单体；线程局部广播；`__sealdb_stale_txn`/`__sealdb_temporary`；BRIE S3 最小实现 | AU-018/019/024 |
| `pkg/parser` | 37,782 | `partial` | S2 | 88 个生产文本改写/辅助 `rewrite_*`（+1 测试）；16 个显式 `SHOW_*_SCHEMA` 伪 schema 等标记；2 块 16 个 thread_local 状态（12 个 `PENDING_*`）；合成函数；AST 承载运行态字段与原文 | AU-004/025/026 |
| `pkg/infoschema` | 9,053 | `simplified` | S0/S2/S3 | `CLUSTER_*` 空表、`TIDB_INDEX_USAGE` 全零、`COLUMN_STATISTICS` 空、`PROCESSLIST` 线程局部、`stats_fm_sketch` golden 驱动空值；`metric_tables.rs` S0 | AU-023 |
| `pkg/ddl` | 18,333 | `simulated` | S2 | 同步就地执行（无 reorg/多 state/owner/job 持久化）；`ALGORITHM/LOCK` 空操作；子分区剥离；生成列/序列默认值哨兵；EXCHANGE/REORG 文本重解析 CHECK | AU-020/021 |
| `pkg/domain` | 1,890 | `simulated` | S2 | 单锁 `Mutex<Inner>`；内存 job（domain 仅置 2 态）；全量 meta 重写 + `temp_dir()/sealdb-meta.lock` 文件锁；lease 默认 0；统计单 blob；集群态内存 | AU-020/022 |
| `pkg/statistics` | 5,483 | `partial` | S1/S2 | stats v2 子集、CMSketch/相关性缺失；单 KV blob；`SEALDB_DEBUG_EST` | AU-022 |
| `pkg/privilege` | 3,268 | `simulated` | S2 | `mprivilege` 单 blob；线程局部身份；认证插件无后端；单锁；手写 SHA1 | AU-027 |
| `pkg/meta` | 4,606 | `simplified` | S1/S2 | JSON meta、`BTreeMap` 全量重载；分区裁剪归属 model 层；嵌套子分区/reorg 状态未建模 | AU-020/032 |
| `pkg/server` | 1,773 | `simplified` | S2 | 不校验密码、固定 scramble；naive `;` 切分多语句；参数拼 SQL 文本；无连接上限/drain/status HTTP/`COM_FIELD_LIST` | AU-031 |

\* `pkg/planner` 的 119,341 行为含 explain 数据的规划相关行。

## 2. T2/T3 逐子系统结论

### 2.1 statistics / infoschema / optimization 输入

- TiDB `pkg/statistics/handle` 的 `mysql.stats_meta/buckets/histograms/topn/fm_sketch` 分表事务化持久化 → SealDB 为 `STATS_STORAGE_KEY` 单 KV blob 全量读写（AU-022），无增量更新、无历史版本、无 GC。
- 直方图/NDV 估计为 stats v2 子集（`range_est.rs`，S1），但 `CMSketch`、列相关性、多列联合分布未实现（D4 缺口）。
- `CLUSTER_*` / 指标表：`metric_tables.rs` 4,465 行定义表 **S0 忠实移植**；但运行时生成器多为空/固定值（`stats_fm_sketch` 明确以 golden 输出为准，AU-023）。

### 2.2 meta / domain / ddl

- 元数据模型字段覆盖较全（`TableInfo`/`ColumnInfo`/`IndexInfo`/`PartitionInfo`/`Job` 状态枚举），但持久化语义与 DDL 生命周期为**同步单锁 + 内存 job**（AU-020）：
  - 无 DDL owner 选举、无 job 队列、无 schema lease 等待、无 `StateDeleteOnly/WriteOnly/Reorg` 多 state 切换；
  - `infoschema()` 与 DDL 争用同一 `Mutex`，高并发 DDL/查询下存在全局串行点；
  - 每次 DDL 全量重写 meta blob，并依赖 `temp_dir()/sealdb-meta.lock` 文件锁。
- 分区：`model/partition.rs` 实现完整 RANGE/LIST/KEY/BIT 裁剪与路由（S1），但分层与 TiDB 相反（meta 依赖 parser AST），且子分区/reorg 未建模（AU-032）。DDL 侧 `ALGORITHM/LOCK` 被接受但无实际在线/非在线路径（AU-021）。

### 2.3 parser bridge

- 以 `sqlparser-rs` 桥接：88 个生产 `rewrite_*` 前置改写/辅助、16 个 `SHOW_*_SCHEMA` 伪 schema 常量、2 块 16 个线程局部状态（12 个 `PENDING_*`）（AU-025）。
- 结论：语法覆盖面较广（可解析 TPC-H 与大量 TiDB 测试 SQL），但错误位置、字符集/collation 语义、注释/提示/优化器 hint、`EXTRACT`/`INTERVAL` 等通过文本协议补丁实现，存在 D2/D7/D9 风险；AST 仍携带 `orig_text`/planner 运行态字段（AU-026）。

### 2.4 server / protocol

- MySQL 文本协议可连通（握手、TLS、压缩、ping/query/quit/init_db、basic prepared stmt、binary resultset）。
- 实质缺口（AU-031）：
  1. **不校验密码**（仅 `user_exists`，默认 grant table 关闭时任意用户进入）；
  2. **多语句截断 bug**（`split(';')` 破坏字符串字面量）；
  3. 预处理语句参数**以 SQL 文本回填**而非参数化执行/类型保持；
  4. 无连接数限制、无优雅 drain、无 status HTTP、无 `COM_FIELD_LIST` 等扩展命令；
  5. 二进制结果集列元数据固定，缺字段类型/长度/标志精确回传。

### 2.5 privilege

- RBAC 模型与内置权限列表规模较大（3,252 行），但持久化为 `mprivilege` 单 blob，检查依赖线程局部 `user/active_roles`（AU-027）。
- 认证仅名称白名单，无 LDAP/auth_socket/token/证书等后端；与 `pkg/server` 的“不验证密码”叠加，默认配置下访问控制本质依赖网络隔离。

### 2.6 session / KV / BRIE

- `pkg/session` 34,571 行单体；会话态跨 crate 线程局部广播；golden 拦截器为 P0（AU-018/019）。
- BRIE S3 仅最小 GET/PUT SigV4，仅环境变量注入（AU-024）；`pkg/store` 单机 KV/TiKV 试验路径见 Phase 0 baseline 与 AU-012。

## 3. 自动扫描命中的人工确认状态

| 启发式类别 | 基线命中 | 人工确认结果 |
|---|---:|---|
| `db_gates`（`current_db_name()`） | 18 处 / 14 文件 | 全部确认为 S3 golden 门控，归 AU-001/002；**扫描器盲区**：`pkg/session` 4 个 golden 拦截器（`DB` 常量比较）未被扫描命中，已由 E1 精读补登 AU-018 |
| `explain_files`（`explain*.rs`） | 8 文件 | 全部为 golden EXPLAIN 生成/伪装的 S3/S2，归 AU-001/002/028（`explain.rs` 中真实渲染部分为 S2 带 schema 特判） |
| `synth_files`（`__sealdb*` 符号） | 11 文件 | 全部确认为跨层哨兵/合成函数/伪 schema 协议，归 AU-004/008/021/025 |
| `env_files`（`SEALDB_*`） | 见 baseline `env_files` | 行为型开关（AU-006/010/011/012/015/018）与调试打印（AU-007/019/021/022/030）已区分登记；调试打印类 P3，行为型开关按功能影响定级 |
| `include_str!` 嵌入数据 | 5 个文件 | `explain_tpch_data.txt` + `pkg/session/*_data.txt` ×4，均已建卡（AU-001/018） |
| `schema_const_gates`（补充规则） | 12 处 | 4 处 `pkg/session/*` `const DB` 即 AU-018 的 schema 守卫（原 `current_db_name()` 扫描盲区）；其余为 `DB_PREFIX`/`__SEALDB_*` 合成符号常量（归 AU-004/025） |
| `include_str!` 目标文件行数（补充规则） | 5 个文件 / 12,848 行 | 5 个目标文件均存在，行数复验：`rule_join_reorder_casetest` 7602、`hint_casetest` 1852、`integration_casetest` 1655、`join_reorder_through_projection` 1332、`explain_tpch` 407 |

## 3.1 延后/无法在当前环境验证的项

1. **真实 TiKV/PD 集群行为**（Region 路由、2PC、TSO、MPP 跨节点、failpoint 故障注入）：仓库无外部 TiKV 依赖可跑完整 `--store tikv`；相关结论来自静态代码（AU-012/020/022）。
2. **高并发/大规模性能基准**：需独立基准环境，见 Phase 4 报告口径（若本机无法接受完整 TPC-H/多节点对比，则以可复现的微基准 + 静态复杂度/内存证据标注）。
3. **跨版本兼容**：meta JSON 格式、stats blob、grant blob 均非 TiDB protobuf/SQL 表格式，无法与 TiDB 数据目录互操作（设计使然，标记为 S2 限制而非缺陷）。

## 4. 剩余文件加权抽样（规范 §7 规则 3：≥20%）

基线 302 个生产文件：45 个 >1000 行文件已 100% 建卡（见 §1 与 `cards/`）；其余 257 个文件中，218 个文件在卡片/包级 README 中被逐名引用。对剩余 **84 个未逐名引用文件（15,076 生产行）** 按 `(包维度, 文件大小, 风险信号)` 加权抽样精读 **27 个 / 9,447 行**（文件覆盖 32.1%，生产行覆盖 **62.7%**；另经 `rg` 全覆盖检索 84 文件无 DB 门控/`__sealdb` 合成符号，仅 5 文件含 `SEALDB_*` env）。

| 抽样文件 | 生产行 | 分级 | 观察 |
|---|---:|---|---|
| `pkg/planner/core/memtable_extractor.rs` | 906 | S1 | EXPLAIN MemTableScan 谓词提取，结果写入 `pushed` 文本片段（印证 AU-013） |
| `pkg/types/mydecimal.rs` | 788 | S0 | 自实现十进制算术/舍入/格式化，5 个单测，无数值占位 |
| `pkg/planner/core/natural_join.rs` | 667 | S1 | NATURAL JOIN 解析后按 catalog 重写为 USING/ON 等值链 |
| `pkg/executor/trace.rs` | 667 | S1 | TRACE PLAN CE_trace JSON 生成（格式化/去重/排序），真实统计输出 |
| `pkg/session/default_function.rs` | 662 | S1/S2 | DEFAULT(col) 解析到 default_expr，依赖默认值表达式文本（关联 AU-021） |
| `pkg/util/collate/general_ci.rs` | 603 | S0 | general_ci 权重表（u16 BMP 映射），常量表移植 |
| `pkg/store/copr/dag.rs` | 473 | S1/S2 | 最小 tipb DAG request/response（prost，与 TiKV wire 兼容）；pushdown 子集 |
| `pkg/store/copr/mpp_exchange.rs` | 445 | S2 | MPP exchange RPC（DispatchMPPTask/EstablishMPPConnection/CancelMPPTask）最小子集 |
| `pkg/session/import_into.rs` | 464 | S2 | 合法 `IMPORT INTO` 校验后 **no-op 返回空结果**（无 importer 后端），登记 AU-035 |
| `pkg/executor/sortexec/parallel_sort_worker.rs` | 464 | S2 | 并行排序 worker 存在；`SEALDB_SORT_CONCURRENCY` env 控制；注释自述缺 chunk-channel/parallel spill |
| `pkg/expression/sql_digest.rs` | 388 | S1 | SQL digest 归一化文本 + SHA-256 + 语句摘要回查注册表 |
| `pkg/executor/batch_point_get.rs` | 311 | S2 | 完整 `emitted: bool` 全量物化；注释自述缺 coprocessor batch get/lock wait；计入 16/31 |
| `pkg/sessiontxn/txn_manager.rs` | 273 | S2 | 简化会话级单 TxnHandle ensure/commit（AU-033）；注释自述缺 XA/阻塞锁等待 |
| `pkg/executor/aggfuncs/aggfuncs.rs` | 260 | S1 | 聚合函数 trait + DISTINCT/JSON/collation 键实现 |
| `pkg/executor/aggfuncs/func_group_concat.rs` | 228 | S1/S2 | 真实 GROUP_CONCAT（含 ORDER BY/SEPARATOR/DISTINCT）；使用 thread_local 保存 max_len |
| `pkg/executor/sortexec/topn.rs` | 218 | S2 | `emitted: bool` 全量物化；但含 spill（`sort_spill.rs`）与堆实现；注释自述缺并行 TopN worker |
| `pkg/executor/sortexec/sort_spill.rs` | 80 | S2 | 排序落盘 + k 路归并；注释自述缺流水化 chunked merge |
| `pkg/executor/aggregate/agg_stream_executor.rs` | 69 | S2 | StreamAgg 仅包装 HashAggExec（无真流式）；注释自述缺 sorted GROUP BY/partial agg |
| `pkg/planner/core/plan_cache_lru.rs` | 143 | S1 | LRU 计划缓存桶（参数签名兼容），真实容量淘汰 |
| `pkg/planner/core/rule_join_reorder_dp.rs` | 189 | S1/S2 | 3+ 表 bitmask DP 连接重排（cost v2），限 ≤8 表，部分弥补 AU-003 的 D4 缺口 |
| `pkg/bindinfo/binding_cache.rs` | 121 | S1/S2 | 内存绑定缓存（Mutex<HashMap>，自述 TiDB simplified，无持久化） |
| `pkg/util/rowcodec/decoder.rs` | 164 | S1 | v128 行解码（字段类型分支完整），核心路径真实 |
| `pkg/store/copr/batch_coprocessor.rs` | 231 | S2 | BatchCop 任务分组/均衡子集（保留为客户端库；执行器按 ADR-0015 显式拒绝） |
| `pkg/parser/ast/cte_scope.rs` | 192 | S1/S2 | 将外层 WITH 作用域压入嵌套 SELECT（弥补 AST 缺少 scope 的适配逻辑） |
| `pkg/session/brie_hdfs.rs` | 206 | S2 | WebHDFS 最小对象 IO，仅 `SEALDB_HDFS_NAMENODE` 注入（同 AU-024） |
| `pkg/session/brie_gcs.rs` | 133 | S2 | GCS 最小对象 IO，仅 `SEALDB_GCS_ENDPOINT`/`SEALDB_GCS_ACCESS_TOKEN` 注入（同 AU-024） |
| `pkg/session/brie_agent.rs` | 102 | S2 | BR agent POST/GET 最小协议，仅 `SEALDB_BR_AGENT_ENDPOINT` 注入（同 AU-024） |

抽样结论：
- **未发现新的 S3/S4 生产门控**；84 个未逐名引用文件 DB 门控/合成符号计数均为 0。
- 抽样新增 1 条发现：**AU-035**（P2/S2，`IMPORT INTO` 仅校验不导入，返回成功）。
- 复现/印证既有发现：`batch_point_get.rs`/`topn.rs` 属 16/31 `emitted` 全量物化（AU-014/015）；`memtable_extractor.rs` 向 `pushed` 写入 EXPLAIN 文本片段（AU-013）；`sort_spill.rs`/`agg_stream_executor.rs`/`parallel_sort_worker.rs` 注释自述非完整特性（AU-015）；`brie_{hdfs,gcs,agent}.rs` 仅环境变量端点（AU-024）；`txn_manager.rs` 简化单事务（AU-033）；`rule_join_reorder_dp.rs` 为真实 bitmask DP（≤8 表），部分抵消 AU-003 的“无代价重排”影响。
- 其余 57 个未抽样文件均为小文件（最大 326 行：`errcode.rs`/`errname.rs`/`field_type.rs` 等）或 `cascades`/`sessiontxn/isolation` 极小骨架，风险由所在包级卡覆盖；扫描器 100% 覆盖全部 302 文件。

## 5. Parity manifest `stub`（22 项）闭环

基线 `parity_manifest.status_counts.stub = 22` 逐项归类：

| 聚类 | 文件数 | TiDB 文件 | 对应发现/卡片 |
|---|---:|---|---|
| Cascades 骨架 | 18 | `pkg/planner/cascades/{optimize,enforcer_rules,implementation_rules,transformation_rules,stringer}.go`、`memo/*`、`base/*`、`rule/{rule,rule_type,binder,join/join_to_apply}.go`、`task/*.go` | **AU-003**（`cards/planner/cascades/optimize.md`）：仅 559 行 Rust 骨架/指纹常量，1 group、规则 stub、结果丢弃 |
| Copr 批处理/缓存 | 3 | `pkg/store/copr/{coprocessor_cache,batch_coprocessor,batch_request_sender}.go` | **AU-012**（已修复，ADR-0015；`cards/executor/cop_client.md`）：执行器默认本地 KV 扫描，Cop RPC 显式 opt-in 且使用真实 handle/错误传播/Region 重试，BatchCop/MPP 显式拒绝；`batch_coprocessor.rs` 保留为客户端库 |
| 向量化表达式 | 1 | `pkg/expression/vectorized.go` | 抽样确认 `pkg/expression/vectorized.rs` 27 行 stub；与 AU-005/015（未向量化、逐行求值）一致 |

> 另有 `project/parity/status.json` 中 61 个 `rust_only`（43,986 行）文件：其中 5 个内嵌/测试式模块 + 4 个 session casetest + explain 7 文件集中对应 AU-001/018，其余多为 parser bridge/存储/统计/表达式拆分，已在对应包级卡与抽样中覆盖。

## 6. 结论

Phase 3 覆盖完成：T2/T3 全部目标包均有代码对照卡与包级结论；S3 主要集中在 planner explain / session casetest 两组 golden 伪装（P0）；S2 系统性问题为“全量物化 + 单 blob/单锁 + 简化分布式 + 线程局部状态”。
