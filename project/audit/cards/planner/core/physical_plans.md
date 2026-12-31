# 审计卡：pkg/planner/core/physical_plans.rs

- **包/层级**：T1 · `sealdb-planner`
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读，Phase 2 补全覆盖）
- **抽样依据**：>1000 生产行（1,031 行）；`PhysicalPlan` 是 planner→executor 的核心契约
- **关联账本**：AU-013, AU-028

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/planner/core/physical_plans.go`（`PhysicalPlan` 接口 + 各算子结构体，如 `PhysicalHashJoin`、`PhysicalTableReader`、`PhysicalIndexReader`、`PhysicalProjection`） | `pkg/planner/core/physical_plans.rs`（1,031 行）：`DdlKind`、`FkAction`、`FkNode`、`IndexScanRange`、`IndexMergePath`、`PhysicalPlan` 枚举（:140-660）、`impl PhysicalPlan::explain()`（:670-1000） |
| 关键类型 | 每个算子实现 `PhysicalPlan` 接口（`ExplainInfo()` 动态渲染、`Clone`、`ResolveIndices` 等） | 单一 `PhysicalPlan` 枚举（含 ~30+ 变体），序列化（`#[derive(Serialize)]`）暴露给测试/调试；`explain()` 返回内部字符串 |
| 关键字段 | `TableReader` 保存 plan（带 ranges/conditions）与 store 信息；展示信息由 `ExplainInfo()` 计算，不存入 DB 字段 | `TableReader` 保存 `partition_names`、`partition_access`、`stats_pseudo`、`filter_est`、`range_scan`、`keep_order`、`data_limit`、`pushed: Option<ExprNode>`；`IndexScanRange` 保存 `text: String`（预渲染 range 文本）、`rows`、`filter_rows`、`pseudo`、`partial`、`keep_order`、`keep_order_desc` |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 计划-展示分离 | 计划节点字段是执行语义；`ExplainInfo()` 基于字段实时渲染 | 计划节点**混入大量仅展示字段**：`partition_names`/`partition_access`（注释 “Static EXPLAIN names ... Dynamic EXPLAIN access”）、`stats_pseudo`、`filter_est`、`range_scan`（注释 “EXPLAIN-only handle range ... execution still filters via pushed”）、`keep_order`、`data_limit`（注释 “Also carries a plain pushed LIMIT as (offset, count) so EXPLAIN renders the cop Limit child; execution is unaffected”）、`IndexScanRange.text`（预渲染 TiDB 风格 range 字符串）、`partial`/`pseudo`/`filter_rows`/`keep_order_desc` 等 | **S2/S3** / D1,D8 | 展示信息被写入计划 IR 并随执行路径传递；优化器规则（`rule_having_push_down.rs:281`）还读取 `pushed` 中的展示标记反推基数 |
| 展示专用变体 | 无（执行算子即计划算子） | `StarOrderProjection` 变体（:160-163）注释：“Real projection that only restores `SELECT *` column order a HashJoin build/probe swap reversed. TiDB's join schema keeps logical order, so its EXPLAIN has no Projection here; SealDB's join executor emits probe ++ build, so the reorder must stay for execution while EXPLAIN renders the child directly.” | **S2/S3** / D8 | 用“执行期存在、EXPLAIN 不渲染”的专用算子树补丁，说明执行器输出顺序与 TiDB 计划语义脱节（根因见 AU-030 HashJoin 物化顺序） |
| 数据结构 | 指针/接口组合，算子各异 | 单一枚举 + `Serialize`（计划以 JSON 输出给 oracle/测试？）；`PhysicalPlan::explain()` 生成简写字符串（`TableReader_t[id]` 等） | S1/S2 | 枚举模型本身是合理 Rust 化；但 `Serialize` 使展示字段成为外部可观测契约 |
| EXPLAIN-only 字段的注释 | — | 多处字段注释直接写明“EXPLAIN-only / execution unaffected / EXPLAIN renders ...” | S2 / D8 | 与 AU-013（`pushed` 标记 + `is_explain_marker` 剥离）同族 |
| FK 信息 | `FKCheck`/`FKCascade` 计划算子 | `FkNode { table, index, fk_name, action }` 挂在 Insert/Update/Delete | S1 | 结构对齐 |
| `DdlKind`/`Show`/`Simple` | 分别的 `PhysicalDDL`/`PhysicalShow`/`PhysicalSimpleWrapper` | 枚举变体 `DDL`/`Show`/`Simple` | S1 | 对齐 |

### 2.1 关键信号核实（E1）

- `physical_plans.rs:140-660`：`PhysicalPlan` 枚举；:206-236 `TableReader` 字段含 `partition_names`、`partition_access`、`stats_pseudo`、`filter_est`、`range_scan`、`keep_order`、`data_limit`、`pushed`。
- `physical_plans.rs:48-82`：`IndexScanRange` 含 `text`、`filter_rows`、`pseudo`、`partial`、`keep_order`、`keep_order_desc`。
- `physical_plans.rs:160-163`：`StarOrderProjection` 注释。
- `physical_plans.rs:670-1000`：`explain()` 简写渲染；`StarOrderProjection` 在 :679 渲染为 `Projection(...)`，在 EXPLAIN 侧 `explain.rs:6774` 会被剥离。

## 3. 性能设计评述（非语言本身）

- **计划体积膨胀**：每个 scan 节点携带预渲染 range 文本、多个展示 f64、`partition_names` 等，克隆（`PhysicalPlan: Clone` 被 `predicate_push_down` 等规则频繁克隆）时带来额外字符串分配与拷贝，增加规划期内存/CPU。
- **`explain()` 递归格式化**：仅调试用途；真正 EXPLAIN 在 `explain.rs` 渲染展示字段（部分走静态 fixture，见 AU-001）。
- **`Serialize` 计划**：序列化包含展示字段，外部工具 payload 变大。
- **执行无关字段对执行器的影响**：执行器需忽略 `range_scan`/`data_limit`/`keep_order` 等字段（或在 builder 中剥离 marker），增加复杂度和出错面；`StarOrderProjection` 让执行计划多一层投影搬运整行（性能开销小，但暴露根因）。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| `PhysicalPlan` 承载大量 EXPLAIN-only 字段（`partition_names`/`partition_access`/`stats_pseudo`/`filter_est`/`range_scan`/`data_limit`/`IndexScanRange.text` 等） | `physical_plans.rs:48-82,206-236` | S2/S3 / D1,D8 | P1 | E1（AU-028） |
| 展示专用变体 `StarOrderProjection`（执行存在、EXPLAIN 不渲染） | `physical_plans.rs:160-163`；`explain.rs:6774` | S2/S3 / D8 | P1 | E1 |
| 优化器规则读取 `pushed` 中的展示标记反推基数（跨模块耦合） | `rule_having_push_down.rs:281-334` | S2 / D2,D8 | P2 | E1（AU-029） |
| 计划 `Serialize` 暴露展示字段为外部契约 | `physical_plans.rs:4（derive Serialize）` | S2 / D1 | P3 | E1 |

## 5. 结论

- **模块结论**：`simplified`（枚举化本身 S1，但展示/执行混合字段使计划 IR 偏离 TiDB）
- **置信度**：高
- **未覆盖分支 / 下一步**：统计 `PhysicalPlan` 各变体中仅展示字段数量与执行器读取情况；评估“展示字段回算/外移”重构工作量。

## 6. 修复记录（2026-12-30，AU-004 / AU-013 / AU-028，ADR-0014）

- 新增 `pkg/planner/core/explain_marker.rs` 作为 EXPLAIN-only 标记协议唯一定义（`ExplainMarkerKind` 19 变体、`parse`、`marker_text`、`is_explain_marker`/`is_explain_marker_text`/`is_keep_order_marker` 及家族谓词），`pkg/planner/core/mod.rs` 导出 `explain_marker`。
- `pkg/executor/builder.rs`（删除本地前缀表/字符串判断）、`pkg/planner/core/explain.rs`（keep-order/cop-limit/prefix-index 判定）、`pkg/planner/core/planbuilder.rs`（`plan_marker_text`、keep-order 家族判断、`COP_LIMIT_SEL` 与 `plain_pushed_selection` 判定）改用共享类型化分类。
- ADR-0014 记录“计划层不承载展示字段”目标与按家族增量外移路线。`PhysicalPlan` 展示字段、`StarOrderProjection`、`Serialize` 展示字段、`HashJoin.on`/`Selection.filter` 哨兵与 `pushed` 标记家族的结构化外移仍 open（下一批：HashJoin 哨兵）。

### 第二批 a：HashJoin 哨兵结构化（2026-12-30）

- `PhysicalPlan::HashJoin` 新增 `not_in: bool`、`in_rewrite: bool`、`join_info: Option<String>`（均 `#[serde(skip)]`）：NOT IN 三值语义、IN 改写标记从 `on` 表达式树剥离为结构化字段，半连接等值 ExplainInfo 文案与执行条件分离。
- `planbuilder.rs` / `rule_predicate_push_down.rs` 所有重建 `HashJoin` 的改写点透传三字段；`rule_semi_join` 删除 `IN_REWRITE_MARKER` 与 `__NOT_IN__` 标记追加，`explain.rs` 优先消费 `join_info`。
- 仍 open：`Selection.filter` 展示 Bytes 哨兵、shaped plan 的 `HashJoin.on` 展示 Bytes、`pushed` 标记家族、其余展示字段与 `StarOrderProjection` 外移。

### 第二批 b：Selection 展示哨兵结构化（2026-12-30）

- `PhysicalPlan::Selection` 新增 `filter_info: Option<String>`（`#[serde(skip)]`），Selection 展示文案与可执行 `filter` 分离；OR-IN 形状与 MAXONEROW/scalar-max shaped Selection 不再写 `Value(Bytes)` 展示哨兵，所有重建点透传该字段，`explain.rs` 优先消费 `filter_info`。
- 仍 open：shaped plan 的 `HashJoin.on`/`SemiSpec.on` 展示 Bytes、`pushed` 标记家族、其余展示字段与 `StarOrderProjection` 外移。

### 第二批 c：SemiSpec / shaped Join 展示哨兵结构化（2026-12-30）

- `SemiSpec.explain_info`、shaped `HashJoin.join_info` 与 shaped `MergeJoin.info` 接管半连接/CARTESIAN 展示文本；`HashJoin.on`/`MergeJoin.on` 不再携带展示 Bytes（执行语义保持不变）。
- 仍 open：`pushed` 标记家族、`PhysicalPlan` 展示字段与 `StarOrderProjection` 外移、`Serialize` 清理。

### 第三批 a：IndexLookUpReader 前缀索引元数据结构化（2026-12-30）

- `physical_plans.rs` 新增 `ExplainMeta { prefix_index: bool }` 结构化展示侧车（`#[serde(skip)]`），挂在 `PhysicalPlan::IndexLookUpReader.explain_meta`；`PREFIX_INDEX|` pushed 哨兵迁入 `explain_meta.prefix_index`，`planbuilder::mark_prefix_lookup` 不再写标记，`explain.rs` 直接读取结构字段；`explain_marker.rs` 删除 `PrefixIndex` 变体（现 18 变体）。
- 仍 open：其余 `pushed` 标记家族、`PhysicalPlan` 展示字段与 `StarOrderProjection` 外移、`Serialize` 清理。

### 第三批 c：IndexReader cop Limit 标记结构化（2026-12-30）

- `ExplainMeta` 新增 `cop_limit: Option<CopLimitMeta>`（`Limit` / `Selection` 两态），`IndexReader` 新增 `explain_meta` 侧车；`COP_LIMIT|…`/`COP_LIMIT_SEL|…` 不再进入 `pushed`，`explain_marker` 删除对应两个变体（现 16 变体）。
- 仍 open：其余 `pushed` 标记家族、`PhysicalPlan` 展示字段与 `StarOrderProjection` 外移、`Serialize` 清理。

### 第三批 d：IndexLookUpReader 前缀部分序标记结构化（2026-12-30）

- `ExplainMeta` 新增 `partial_order: Option<(bool, String, i64)>`；`KEEP_ORDER_PARTIAL|…` 不再写入 `IndexLookUpReader.pushed`，改由 `explain_meta.partial_order` 承载；`explain.rs` 读取结构字段；`explain_marker` 删除 `KeepOrderPartial` 变体（现 15 变体）。

### 第三批 e：GLOBAL 分区索引 `_tidb_tid` 标记结构化（2026-12-30）

- `ExplainMeta` 新增 `tid_sel`/`tid_sel_info`；`TID_SEL|…`/`TID_SEL_INFO|…` 不再写入 `IndexReader.pushed`/`IndexLookUpReader.pushed`，改由结构字段承载；`explain_marker` 删除对应两个变体（现 13 变体）。

### 第三批 f：`KEEP_ORDER*` 标记结构化（2026-12-30）

- 新增 `KeepOrderMeta { pseudo, desc, selection }` 与 `ExplainMeta.keep_order`；`KEEP_ORDER`/`KEEP_ORDER_PSEUDO`/`KEEP_ORDER_DESC`/`KEEP_ORDER_PSEUDO_DESC`/`KEEP_ORDER_SEL|…` 不再写入 `IndexReader.pushed`/`IndexLookUpReader.pushed`；`explain_marker` 删除 5 个 keep-order 变体（现 8 变体）。

### 第三批 g：TableReader `ExplainMeta` 与 `PARTIAL_SEL` 标记结构化（2026-12-30）

- `TableReader` 新增 `#[serde(skip)] explain_meta` 展示侧车；新增 `PartialSelMeta { missing, selection }` 与 `ExplainMeta.partial_sel`；`PARTIAL_SEL|…` 不再写入 `pushed`，`explain_marker` 删除 `PartialSel` 变体（现 7 变体）。

### 第三批 h：`FILTER_EST` 标记结构化（2026-12-30）

- 新增 `FilterEstMeta { selection_est, scan_rows, selection }` 与 `ExplainMeta.filter_est`；`FILTER_EST|…` 不再写入 `TableReader`/`IndexReader.pushed`，`explain_marker` 删除 `FilterEst` 变体（现 6 变体）。

### 第三批 i：`MINMAX_SEL`/`MINMAX_TOPN`/`TOPN_PUSH` 标记结构化（2026-12-30）

- 新增 `TopnPushMeta { by_info, offset, count, selection_est, selection }` 与 `ExplainMeta.topn_push`；三个标记不再写入 `TableReader.pushed`，`explain_marker` 删除对应变体（现 3 变体）。

### 第三批 j：`RANGE:`/`RANGE_PSEUDO:`/`RANGE_SEL`/`COP_PROJ_SEL` 文本元数据化（2026-12-30）

- 新增 `RangeMeta`（`Decided { info, pseudo }` / `Selection { selection, info, scan_rows }`）、`CopProjSelMeta { projection, selection }` 与 `ExplainMeta.range`/`ExplainMeta.cop_proj_sel`；四类 range/cop projection 文本不再写入 `pushed`，`explain_marker` 删除 `RangeSel`/`CopProjSel` 变体（现 1 变体：`CopProj`）。

### 第三批 k：`DATA_LIMIT_SEL`/`HYPO_MPP_TIFLASH` 残留 pushed 哨兵结构化（2026-12-30）

- 新增 `DataLimitSelMeta { selection, scan_rows }` 与 `ExplainMeta.data_limit_sel`/`ExplainMeta.hypo_mpp_tiflash`；两类 shaped 读计划标记不再写入 `TableReader.pushed`。

### 第三批 l：`PROBE_LIMIT` 内嵌编码结构化（2026-12-30）

- 新增 `ProbeLimitMeta { offset, count }` 与 `ExplainMeta.probe_limit`；`IndexLookUpReader` 的 probe cop Limit 不再编码进 `probe_selection_info`，残余 Selection 保持原文。

### 第三批 m：`COP_PROJ` 标记结构化（2026-12-30）

- 新增 `ExplainMeta.cop_projection`；reader 的 cop Projection 列表不再写入包装 `Projection.exprs`，`COP_PROJ|` 标记目录清空。

### 第四批 a：形状算子 `info` 外移与 `InfoSchema.skip_rows` 结构化（2026-12-30）

- `ExplainMeta` 新增通用 `info: Option<String>`（`#[serde(skip)]`）；`InfoSchema.pushed`、`NullAwareAntiJoin.info`、`RowProjection.info`、`KeyProjection.exprs` 不再作为执行字段保存在 `PhysicalPlan` 上，统一迁入 `explain_meta.info`，`Serialize` 不再暴露这些展示文本。
- `InfoSchema` 新增执行语义字段 `skip_rows: bool`（`#[serde(skip)]`）；执行器不再从 `pushed` 展示文本解析 `skip_request`/`skip_inspection`，改由 `memtable_extractor::Extracted.skip_rows` 经 `rule_predicate_push_down` 显式传递。

### 第四批 b：`DistinctUnion`/`Window`/`Shuffle` 的 `info` 外移（2026-12-30）

- `DistinctUnion`、`Window`、`Shuffle` 移除执行字段 `info: String`，改挂 `#[serde(skip)] explain_meta: ExplainMeta`，预渲染 ExplainInfo 存入 `explain_meta.info`；`Serialize` 不再暴露这些展示字段。

### 第四批 c：`IndexJoin`/`UnionScan`/`SelectLock` 的 `info` 外移（2026-12-30）

- `IndexJoin`、`UnionScan`、`SelectLock` 移除执行字段 `info: String`，改挂 `#[serde(skip)] explain_meta: ExplainMeta`，预渲染 ExplainInfo（`IndexJoin` 的 `IndexHashJoin|` 前缀仍在文案内）存入 `explain_meta.info`；`Serialize` 不再暴露这些展示字段。
- `IndexJoin`/`UnionScan`/`SelectLock` 的所有构造/重建/透传点（`planbuilder`、`rule_predicate_push_down`、`rule_semi_join`、`explain` 夹具）改为结构化侧车。

### 第四批 d：`HashAgg`/`StreamAgg` 的 `info`/`cop_info` 外移（2026-12-30）

- `ExplainMeta` 新增 `cop_info: Option<String>`（`Some` 表示聚合已下推到 cop task，等价原 non-empty `cop_info`）；`HashAgg`/`StreamAgg` 移除执行字段 `info`/`cop_info`，改挂 `#[serde(skip)] explain_meta: ExplainMeta`；`hash_agg`/`hash_agg_cop`/`stream_agg` 构造函数与 `PhysicalPlan::explain()` 改读写侧车；`Serialize` 不再暴露聚合展示字段。

### 第四批 e：`MergeJoin`/`Apply` 的 `info` 外移（2026-12-30）

- `MergeJoin`/`Apply` 移除执行字段 `info: Option<String>`，改挂 `#[serde(skip)] explain_meta: ExplainMeta`，预渲染 ExplainInfo（含 `Apply` 的 shaped DML 去相关标记）迁入 `explain_meta.info`；`Serialize` 不再暴露 `Apply.info`。

### 第四批 f：`Sort`/`TopN` 的 `by_info` 外移（2026-12-30）

- `Sort`/`TopN` 移除执行字段 `by_info: String`，改挂 `#[serde(skip)] explain_meta: ExplainMeta`，TiDB ExplainInfo（`Column#4`/`select.t.a`）迁入 `explain_meta.info`；`PhysicalPlan::explain()` 改读侧车；`Serialize` 不再暴露 `by_info`。

### 第四批 g：`Apply` 形态结构化（2026-12-31）

- `ExplainMeta` 新增 `apply_form: ApplyForm`（`Other`/`CartesianInner`/`CartesianSemi`/`CartesianInnerOtherCond`）；`Apply` 的语义形态由 planner 构造时写入，消费者不再依赖 `explain_meta.info` 展示文案。
- Apply 透传重建点统一整体传递 `explain_meta`，避免丢失 `apply_form` 等结构化字段。

### 第四批 h：`StarOrderProjection` 收敛为隐藏 `Projection` + `ExplainMeta.hidden`（2026-12-31）

- 删除展示专用变体 `StarOrderProjection`；`ExplainMeta` 新增 `hidden: bool`，标准 `Projection` 新增 `#[serde(skip)] explain_meta: ExplainMeta`。执行期列重排投影仍存在，EXPLAIN 对 `explain_meta.hidden` 的 `Projection` 直接渲染子计划，`Serialize` 不再暴露隐藏标记。
- `planbuilder` 的隐藏星号列重排构造点改用 `ExplainMeta { hidden: true, .. }`，所有 `Projection` 构造/重建/透传点保留 `explain_meta`；`explain.rs`/`executor/builder.rs`/`session.rs` 合并原 `Projection | StarOrderProjection` 匹配；`rule_*` 与 shaped 夹具重建 Projection 时透传侧车。

### 第四批 i：`TableReader.stats_pseudo` 迁入 `ExplainMeta`（2026-12-31）

- `TableReader` 删除执行展示字段 `stats_pseudo: bool`，改由 `ExplainMeta.stats_pseudo` 承载；`Serialize` 不再输出该字段；`table_reader`/helper 构造与 `planbuilder`/`rule_*`/`explain` 的读写、模式匹配统一迁移到侧车（匹配臂嵌套绑定或整体透传 `explain_meta`）。

### 第四批 j：`TableReader.filter_est` 迁入 `ExplainMeta.filtered_est`（2026-12-31）

- `TableReader` 删除执行展示字段 `filter_est: Option<f64>`，改由 `ExplainMeta.filtered_est` 承载（与手算 cop Selection 的 `ExplainMeta.filter_est: Option<FilterEstMeta>` 分离）；`Serialize` 不再输出该字段；构造、缩放、模式匹配与夹具同步迁移。

### 第四批 k：reader `partition_access` 迁入 `ExplainMeta`（2026-12-31）

- `TableReader`/`IndexLookUpReader`/`IndexReader`/`IndexMerge` 删除执行展示字段 `partition_access: String`，改由 `ExplainMeta.partition_access` 承载；`IndexMerge` 新增 `#[serde(skip)] explain_meta: ExplainMeta`，`Serialize` 不再输出该字段。
- 构造、规则重建、模式匹配与 EXPLAIN/access 渲染统一读写侧车；shaped 夹具（`plan_overrides.rs`）与 EXPLAIN schema patch（`explain_schema_patches.rs`）同步迁移。

### 第四批 l：`TableReader.data_limit` 迁入 `ExplainMeta`（2026-12-31）

- `TableReader` 删除展示字段 `data_limit: Option<(u64, u64)>`，改由 `ExplainMeta.data_limit` 承载，`Serialize` 不再输出该字段。
- `planbuilder`、`rule_*`、`explain` 的 `TableReader` 构造/模式匹配与 Limit 缩放统一读写侧车；`executor/builder.rs` 从 `explain_meta.data_limit` 推导 `pushed_limit`；`plan_overrides.rs` / `explain_schema_patches.rs` 夹具同步迁移。

### 第四批 m：`TableReader.range_scan` 迁入 `ExplainMeta`（2026-12-31）

- `TableReader` 删除展示字段 `range_scan: Option<String>`，改由 `ExplainMeta.range_scan` 承载，`Serialize` 不再输出该字段。
- `planbuilder`、`rule_*`、`window`、`explain` 的 `TableReader` 构造/模式匹配与范围扫描元数据读写统一迁移到侧车；`executor/builder.rs` 与 `session` 计划缓存判定改读 `explain_meta.range_scan`；`plan_overrides.rs` / `explain_schema_patches.rs` 夹具同步迁移。

### 第四批 n：`IndexReader`/`IndexLookUpReader.range_scan` 迁入 `ExplainMeta`（2026-12-31）

- `IndexLookUpReader`/`IndexReader` 删除展示字段 `range_scan: Option<IndexScanRange>`，改由 `ExplainMeta.index_range_scan` 承载，`Serialize` 不再输出该字段；`IndexScanRange` 补充 `PartialEq`。
- `planbuilder`、`rule_predicate_push_down`、`rule_semi_join`、`window`、`explain` 的构造/匹配/规则重建与范围渲染统一读写侧车；`executor/builder.rs` 与 `session` 计划缓存判定改读 `explain_meta.index_range_scan`；`plan_overrides.rs` shaped 夹具同步迁移。
- `PhysicalPlan` 枚举显式 `#[allow(clippy::large_enum_variant)]`：reader 执行字段保持内联布局，迁移后 `IndexMerge` 与次大变体尺寸差触发 clippy 阈值。

### 第四批 o：`IndexMergePath` 展示字段迁入 `ExplainMeta.index_merge_paths`（2026-12-31）

- `IndexMergePath` 删除展示字段 `range`/`index_columns`/`keep_order`/`desc`/`limit`/`topn`/`tid_selection`/`selection_est`/`table_scan_pseudo`，改由 `IndexMergePathMeta` + `ExplainMeta.index_merge_paths` 按 `paths` 同序承载；`Serialize` 不再暴露这些字段。
- `planbuilder` 内部以 `IndexMergeArm` 规划，5 处 `PhysicalPlan::IndexMerge` 构造点经 `split_index_merge_arms` 拆分执行路径与侧车；`strip_embedded_merge_limit` 同步清空侧车 `limit`。
- `rule_predicate_push_down` 重建 `IndexMerge` 时透传完整 `explain_meta`；`explain.rs` 渲染与 `session` 计划缓存判定改读 `index_merge_paths`，`executor/distsql.rs` 只消费执行 `paths`。
- 验证：fmt/clippy、单元测试（73/30/139）、`PASS: memory=255 tikv=0 skipped=0`、`audit_gate.py` 通过。

### 第四批 p：shaped `pushed` Bytes 展示文本迁入 `ExplainMeta.cop_selection_info`，删除 `explain_marker` 垫片（2026-12-31）

- `ExplainMeta` 新增 `cop_selection_info: Option<String>`，承载 shaped reader 的 EXPLAIN-only cop Selection 文案；原 `bytes_info(...)` 写入 `TableReader`/`IndexReader.pushed` 的 5 处 shaped 构造点全部改为侧车字段且 `pushed: None`。
- 删除 `pkg/planner/core/explain_marker.rs` 及 `mod.rs` 模块声明；`bytes_info`/`pushed_is_bytes_info`/`bytes_marker`/`is_explain_marker`/`is_reader_marker` 全部移除，`pushed` 仅保留真实可求值行谓词。
- 验证：fmt/clippy、单元测试（70/30/139）、`PASS: memory=255 tikv=0 skipped=0`、`audit_gate.py` 通过。

### 第四批 q：`Selection.filter_info` 迁入 `ExplainMeta.info`（2026-12-31）

- `Selection` 删除展示字段 `filter_info: Option<String>`，新增 `#[serde(skip)] explain_meta: ExplainMeta`；预渲染过滤文案改由 `explain_meta.info` 承载，`Serialize` 不再暴露该字段。
- 全部 Selection 构造/重建/透传点（`planbuilder`、`rule_semi_join`、`rule_predicate_push_down`、`rule_having_push_down`、`rule_join_reorder` 测试夹具、`plan_overrides.rs`）改为写入 `ExplainMeta::default()` 或透传 `explain_meta`；`explain.rs` 渲染与 `set_filter_est` 改读/克隆侧车。
- 验证：fmt/clippy、单元测试（70/30/139）、`PASS: memory=255 tikv=0 skipped=0`、`audit_gate.py` 通过。

### 第四批 r：`PointGet`/`BatchPointGet` 展示字段迁入 `ExplainMeta`（2026-12-31）

- `PointGet` 移除展示字段 `handle_unsigned`/`global_index`/`common_handle`，`BatchPointGet` 移除 `global_index`/`common_handle`；`ExplainMeta` 新增同名字段，两变体新增 `#[serde(skip)] explain_meta: ExplainMeta`，`Serialize` 不再暴露这些展示字段。
- 构造点把原字段值写入侧车，规则重建透传完整 `explain_meta`；EXPLAIN 的 Point_Get/Batch_Point_Get access 渲染改读侧车。

### 第四批 s：reader `partition_names` 迁入 `ExplainMeta`（2026-12-31）

- `TableReader`/`IndexLookUpReader`/`IndexReader` 移除展示字段 `partition_names`；`ExplainMeta` 新增 `partition_names: Vec<String>`，`Serialize` 不再输出该展示字段；执行仍以原始分区 id `partitions` 为准（`PointGet`/`BatchPointGet` 保留执行字段 `partition_names`）。
- 全部 reader 构造/模式匹配/重建点改为在 `explain_meta` 中读写或透传分区名；EXPLAIN access 渲染从侧车读取；shaped reader 夹具改为默认空分区名。

### 第四批 t：`MergeJoin` 展示 key 迁入 `ExplainMeta`（2026-12-31）

- `MergeJoin` 移除展示字段 `left_key`/`right_key`；`ExplainMeta` 新增 `merge_left_key`/`merge_right_key`，`Serialize` 不再输出这两个 EXPLAIN 标签。
- 构造、规则透传与重建点改为在侧车中读写 key 标签；无 key 的 MergeJoin 保持空串默认；EXPLAIN 布局/渲染/基数判定从侧车读取。

### 第四批 u：reader `index_columns` 迁入 `ExplainMeta`（2026-12-31）

- `IndexReader`/`IndexLookUpReader` 移除展示字段 `index_columns: Vec<String>`；`ExplainMeta` 新增同名字段；`Serialize` 不再暴露 reader 索引列展示字段，执行器仍以 `index` 名称与分区/范围字段构建访问路径。
- `planbuilder`、`rule_predicate_push_down`、`rule_semi_join`、`window` 的构造/模式匹配/重建点改为在 `explain_meta.index_columns` 读写或透传；`explain.rs` 访问渲染与 null-reject 判定改读侧车；fixture 用 `with_index_columns` 写入侧车。

### 第四批 v：`Selection.est_rows` 迁入 `ExplainMeta`（2026-12-31）

- `Selection` 移除展示/统计字段 `est_rows: Option<f64>`；`ExplainMeta` 新增 `selection_est: Option<f64>`，`Serialize` 不再暴露该字段；全部构造、重建与估算路径改为读写或透传侧车。

### 第四批 w：`IndexLookUpReader` 展示/统计字段迁入 `ExplainMeta`（2026-12-31）

- `IndexLookUpReader` 移除 `selection_info: Option<String>`、`probe_selection_info: Option<String>`、`probe_est: f64`；`ExplainMeta` 新增同名字段，`Serialize` 不再输出这些字段。构造/重建/估算路径改为读写或整体透传侧车；执行器 `index_fetch` 的 Limit 元数据也从 `explain_meta.selection_info` 读取。

### 第四批 x：`IndexMerge` 估算字段迁入 `ExplainMeta`（2026-12-31）

- `IndexMerge` 移除 `est_rows: Option<f64>`、`probe_est: f64`、`logical_est: Option<f64>`；`ExplainMeta` 新增 `index_merge_est`/`index_merge_logical_est`，复用 `probe_est` 并扩展文档说明；`Serialize` 不再输出这些字段。构造、重建、规则缩放与 EXPLAIN 估算均改读侧车。

### 第四批 y：`Projection`/`HashJoin`/`MergeJoin.est_rows` 迁入 `ExplainMeta`（2026-12-31）

- `Projection`/`HashJoin`/`MergeJoin` 移除展示/统计字段 `est_rows: Option<f64>`；`ExplainMeta` 新增 `projection_est` 与 `join_est`，`HashJoin` 补齐 `#[serde(skip)] explain_meta`，`Serialize` 不再输出这些字段。
- 全部构造、模式匹配、规则重建与 EXPLAIN 基数覆写改读/透传 `explain_meta.projection_est`/`join_est`；shaped 夹具与执行器 `HashJoin` 模式同步迁移。

### 第四批 z：`HashAgg`/`StreamAgg`/`IndexJoin`/`UnionScan`/`DistinctUnion`/`NullAwareAntiJoin.est_rows` 迁入 `ExplainMeta`（2026-12-31）

- 六个变体移除 `est_rows: f64`；`ExplainMeta` 新增 `agg_est: f64`（`HashAgg`/`StreamAgg`/`DistinctUnion`）、`index_join_est: f64`、`union_scan_est: f64`、`null_aware_anti_join_est: f64`，`Serialize` 不再暴露这些字段。
- `hash_agg`/`hash_agg_cop`/`stream_agg` 构造函数与全部规则/EXPLAIN 匹配改为侧车读写，保留原基数估算语义。

### 第四批 aa：`HashJoin.join_info` 迁入 `ExplainMeta.info`（2026-12-31）

- `HashJoin` 移除展示文本字段 `join_info: Option<String>`；半/反连接及 shaped join 的预渲染 ExplainInfo 改由 `ExplainMeta.info` 承载，`Serialize` 不再输出该字段。
- 全部构造、模式匹配、规则重建与 EXPLAIN 渲染改为读写或透传侧车 `info`，执行语义不变。

### 第四批 ab：索引 seek ranges 进入计划执行 IR（2026-12-31，AU-013②）

- 新增 `IndexSeekRange`（logical low/high 边界、inclusive 标记、`high_prefix`）作为索引读取的执行访问 IR；`IndexReader`/`IndexLookUpReader` 新增 `#[serde(skip)] seek_ranges: Option<Vec<IndexSeekRange>>`。
- `seek_ranges` 与 `explain_meta.index_range_scan` 职责分离：前者是可执行范围（编码后的 key 值），后者仍是 EXPLAIN 展示文本；全部 reader 构造/重建点同步补齐字段，最终由 `planbuilder::stamp_index_seek_ranges` 统一写入。
