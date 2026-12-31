# 审计卡：pkg/planner/core/explain.rs

- **包/层级**：T1 · `sealdb-planner`（core）
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读，Phase 2 / Wave 1）
- **抽样依据**：文件大小（19,210 行）、风险信号（9 处 DB 名门控、52 处 SQL 文本匹配、EXPLAIN fixture 分发、2 处 `__sealdb` 合成符号、2 处 `SEALDB_*` 环境变量）
- **关联账本**：AU-001, AU-002, AU-006

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/planner/core/explain.go` + `explain_*.go` | `pkg/planner/core/explain.rs` |
| 行数（非测试） | 多个文件合计约数千行 | 19,210 行（单文件） |
| 关键类型 | `ExplainTask`、`Row`、`ExplainFormat`、`physicalPlan` walker | `PhysicalPlan`、`ExplainRow`、`ExplainFormat` |
| 关键函数 | `ExplainPhysicalPlan` / `RenderResult` / `explainPhysicalPlan` | `explain_result` (:14)、`explain_analyze_result` (:1513)、`explain_rows_with_hints` (:4227)、`explain_rows`（通用渲染）、`explain_hint` (:87)、`explain_binary_plan` (:526) |
| 调用链 | `executor/explain.go → planner/core/explain.go → 物理算子树` | `session → explain_result(plan, format, hint_text) → fixture 分发 → 通用渲染` |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定（S0–S4） | 说明 |
|---|---|---|---|---|
| 数据结构 | 递归遍历 TiDB `PhysicalPlan` 树，算子自带 `ExplainInfo()` | 遍历 SealDB `PhysicalPlan` 枚举，字符串化 `id / est_rows / task / access / info` | S1 | 数据结构同构，但所有渲染在单文件内以大量字符串拼接完成 |
| 主流程/控制流 | 真实计划树 → 算子 `ExplainInfo()` → 格式渲染 | **先查 7 个静态 fixture 模块**（`explain_planner_integration` :21、`explain_index_casetest` :25、`explain_tpch` :28，以及 `explain_rows_with_hints` :4228-4240 的 4 个模块）；命中则直接返回预录行；未命中才走通用渲染 | **S3** | 见 AU-001 |
| DB 名门控补丁 | 无（对任意 schema 行为一致） | `explain.rs` 内 18 处 `current_db_name()` 调用（7 个 `explain_*.rs` 另 8 处，合计 26 处），其中约 12 处为**测试 Schema 名门控**（`explain_cte` :2892/:3217/:3290、`executor__expand` :4254、`explain_complex` :4626、`planner__core__plan` :4808、`executor__executor` :4959/:5127、`executor__issues` :5011），命中后替换/重排行或直接返回静态行 | **S3** | 见 AU-002 |
| 错误分支 | 计划为空/格式非法时报错 | `explain_tpch` 等返回 `None` 回退；格式分支使用 `_ =>` 默认 | S1 | — |
| 边界语义 | `EXPLAIN ANALYZE` 运行时统计来自真实执行 | `explain_analyze_result` 对 `planner__core__integration` 直接返回静态结果（:1524-1529）；`num_rpc:1` 为硬编码（:1534-1537） | **S3** | 运行时统计被静态值部分替代 |
| 算法复杂度 | 单次树遍历 O(N) | 通用路径 O(N)；fixture 匹配为 SQL 文本规范化 + 线性表查找 | S1/S3 | 静态表查找本身廉价，但牺牲了真实性 |

### 2.1 DB 名门控明细（E1）

| 位置 | 门控 schema | 行为 | 判定 |
|---|---|---|---|
| `explain_physical_plan` 分发 :4228 | `planner__core__casetest__physicalplantest__physical_plan` | 预录物理计划 EXPLAIN 行 | S3 |
| `explain_cascades_integration` 分发 :4232 | `planner__cascades__integration` | 预录 Cascades 套件计划行 | S3 |
| `explain_planner_issue` 分发 :4236 | `planner__core__issuetest__planner_issue` / `test` | 预录 issue 套件计划行 | S3 |
| `explain_join_reorder2` 分发 :4239 | `planner__core__join_reorder2` | 预录 join reorder 计划行 | S3 |
| `explain_expand_rollup` :4253 | `executor__expand` + SQL 含 `with rollup` | 执行走 `HashAgg`，EXPLAIN 却渲染 `Expand` 节点 | S3 |
| `explain_cte_year_total` :2891 | `explain_cte` | TPC-DS Q7 静态 `cte_static_rows` | S3 |
| `explain_cte_all_data_join` :3216 | `explain_cte` | 静态行 | S3 |
| `explain_cte_derived_dml` :3289 | `explain_cte` | 静态行 | S3 |
| `patch_explain_complex_left_outer_join` :4622 | `explain_complex` | 截断通用行后追加静态 join 计划 | S3 |
| `patch_planner_core_plan_ids` :4807 | `planner__core__plan` | 按行 stem 模式重编号复现 TiDB plan id | S3 |
| `patch_executor_suite_explain_rows` :4958 | `executor__executor` | 按行 stem 改写列名 / 标记 | S3 |
| `patch_executor_suite_analyze_rows` :5010 | `executor__issues` / `executor__executor` | 静态改写 ANALYZE id 与 runtime stats | S3 |
| `explain_issue_60080_scalar_subquery_apply` :5270 | 内部 SQL 形状匹配 | 固定 Apply/Selection 形状 | S3 风险 |
| `explain_hint` :91 / `explain_binary_plan` :529 | — | 仅用当前 schema 拼 `schema.table.col` 与 plan id 基准 | S1（合理） |
| `explain_exists_recursive_cte_apply` :2511 / `explain_in_materialized_cte_semi_join` :2678 | — | 用 schema 名拼 EXPLAIN info 字符串 | S1（字符串上下文） |
| `walk_with_parent` :7170/:7189、`emit_cop_children` :12074、`emit_cte_recursive_part` :8396、`column_schema` :13673 | — | 默认回退到 `current_db_name()` 以补全未限定表名 | S1 |

## 3. 性能设计评述（非语言本身）

- **算法/数据结构**：通用路径是计划树单遍遍历 + 行字符串生成，复杂度 O(N)，与 TiDB 渲染阶段同阶。
- **执行模型**：EXPLAIN 渲染为纯同步内存操作，不涉及批式/并发差异。
- **资源与退化风险**：fixture 表在 `explain_tpch` 中通过 `OnceLock` 缓存解析结果（`explain_tpch.rs:34-44`），不构成运行时性能瓶颈；主要风险是**正确性/可观测性**——EXPLAIN 输出无法作为计划真实性的证据。
- **实测证据**：本轮无；待 Phase 4 用 `EXPLAIN FORMAT='verbose'`/`EXPLAIN ANALYZE` 对非测试 schema 做差分。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| 7 个静态 EXPLAIN fixture 模块从生产分发路径可达 | `explain.rs:21,25,28,1524,4228-4240` + 7 个 `explain_*.rs` | S3 / D8 | P0 | E1 |
| 通用渲染中的 DB 名 + SQL 文本门控静态补丁 | `explain.rs:4253,4622,4807,4958,5010,5270` 等 | S3 / D8 | P0 | E1 |
| `EXPLAIN ANALYZE` 静态覆盖与硬编码 `num_rpc:1` | `explain.rs:1524-1537` | S3 / D8,D10 | P1 | E1 |
| fixture 匹配依赖规范化 SQL 文本，非计划结构 | `explain_*.rs::norm` | S3 / D11 | P1 | E1 |
| 调试环境变量在渲染路径读取（`SEALDB_DEBUG_HINT`/`SEALDB_DEBUG_EST`） | `explain.rs:89,17386` | S1 / D11 | P3 | E1 |

## 5. 结论

- **模块结论**：`simulated`
- **置信度**：高（E1 直接读到门控条件、静态数据表及生产调用点；EXPLAIN 分发位于 `explain_result` 公共入口，无 `#[cfg(test)]` 或环境变量保护）。
- **未覆盖分支 / 下一步**：
  1. 逐条核对 7 个 fixture 模块命中键的完整清单，统计生产可达性（任意用户创建同名 DB 即可触发）。
  2. 记录去模拟化方案：将 fixture 移入测试特性（`cfg(test)`/feature gate），用真实渲染 + 通用差异容忍规则替代。
  3. 补 `EXPLAIN` 去模拟回归测试：同一 SQL 在任意 schema 下输出必须随计划变化。

## 6. 修复记录（2026-12-30，AU-007）

- 已删除渲染路径的 `SEALDB_DEBUG_HINT`、`SEALDB_DEBUG_EST` 等调试 env 读取与 stderr 打印。
- 前置 P0 去模拟化（AU-001/AU-002，ADR-0008）已完成：schema/SQL 文本门控与静态 fixture 已移出生产路径。

### 修复记录（2026-12-30，ADR-0014 第二批 b）

- `node_meta` 渲染 `PhysicalPlan::Selection` 时优先消费结构化 `filter_info`，回退到 `filter` 表达式渲染；`set_filter_est` 重建 `Selection` 时透传 `filter_info`。

### 修复记录（2026-12-30，ADR-0014 第二批 c）

- `quantified_join_other_cond` 改为同时识别 `join_info` 与旧 `on` Bytes 回退，`HashJoin` 基数估计（`merge_logical_est`）不再依赖 `on` 中的展示 Bytes；`semi_explain_override` 旧回退保留给测试夹具。

### 修复记录（2026-12-30，ADR-0014 第三批 a）

- `IndexLookUpReader` 的前缀索引渲染直接读取结构化 `explain_meta.prefix_index`，删除 `prefix_index_marker` 与对 `PREFIX_INDEX|` pushed 哨兵的解析。

### 修复记录（2026-12-30，ADR-0014 第三批 f）

- keep-order 判定（`keep_order_pushed`/`keep_order_pseudo_pushed`/`keep_order_desc_pushed`/`keep_order_sel_pushed`）改读 `ExplainMeta.keep_order`；`est_rows`、IndexReader/IndexLookUp 渲染、access 标签与 GLOBAL pin 检测（含 `keep_order.selection` 的 `_tidb_tid`）改读结构化字段。

### 修复记录（2026-12-30，ADR-0014 第三批 g）

- TableReader 渲染、`stats:partial[…]` 扫描标注、Selection 行与 `data:Selection` access 标签改读 `ExplainMeta.partial_sel`；删除 `partial_sel_pushed` 与 `marker_sel_info` 的 partial 分支。

### 修复记录（2026-12-30，ADR-0014 第三批 h）

- `filter_est_marker` 改读 `ExplainMeta.filter_est`；TableReader/IndexReader 渲染、Selection/IndexFullScan 估算、`data:Selection`/`index:Selection` access 标签、`est_rows`、DOT 与 CTE Seed Part 改读结构化字段。

### 修复记录（2026-12-30，ADR-0014 第三批 i）

- `minmax_sel_pushed`/`minmax_topn_pushed` 改读 `ExplainMeta.topn_push`；TableReader cop TopN/Selection 渲染、union/parent TopN 判定与 `data:TopN`/`data:Selection` access 标签改读结构化字段。

### 修复记录（2026-12-30，ADR-0014 第三批 j）

- `range_decided`/`range_sel`/`range_sel_info`/`cop_proj_sel` 改读 `ExplainMeta.range`/`explain_meta.cop_proj_sel`；TableReader/IndexReader/IndexLookUpReader 渲染、`data:TableRangeScan`/`data:Selection`/`data:Projection`/`index:IndexRangeScan`/`index:Selection` access 标签与 `est_rows` 改读结构化字段统一迁移完成。

### 修复记录（2026-12-30，ADR-0014 第三批 k）

- `has_data_limit_sel`、TableReader 的 Limit/Selection 渲染、假想 TiFlash MPP 静态行分支与 `est_rows` 改读 `ExplainMeta.data_limit_sel`/`ExplainMeta.hypo_mpp_tiflash`。

### 修复记录（2026-12-30，ADR-0014 第三批 l）

- 删除 `probe_limit_marker`；IndexLookUpReader 渲染与 `push_index_lookup_pushdown_cop` 改读结构化 `ExplainMeta.probe_limit`，`probe_selection_info` 仅承载残余 Selection 文本。

### 修复记录（2026-12-30，ADR-0014 第三批 m）

- `cop_projection_marker`/`union_arm_projection`/TableReader 与 IndexReader 的 access 标签改读 `ExplainMeta.cop_projection`；删除 `COP_PROJ|` 前缀解析。

### 修复记录（2026-12-30，ADR-0014 第三批 n）

- 删除 `is_not_in_marker_expr`/`contains_not_in_marker` 与 `explain_join_cond` 的 `__NOT_IN__` 遗留哨兵过滤分支，join `on` 直接用可执行谓词渲染。

### 修复记录（2026-12-30，ADR-0014 第四批 b）

- HashAgg（DistinctUnion）/Window/Shuffle 的 ExplainInfo 渲染与窗口 `partition by` 判定改读 `explain_meta.info`，不再读取计划节点的展示字段。

### 修复记录（2026-12-30，ADR-0014 第四批 c）

- `IndexJoin`/`UnionScan`/`SelectLock` 的渲染（含 `IndexHashJoin|` 前缀拆分）与 `collect_plan_hints` 的 `inl_hash_join` 提示判定改读 `explain_meta.info`。

### 修复记录（2026-12-30，ADR-0014 第四批 d）

- `HashAgg`/`StreamAgg` 的渲染、`stream_parent` 的 cop 聚合判定（`explain_meta.cop_info.is_some()`）、`lateral_probe_output_columns`、`stream_agg_has_order_firstrow` 与派生 HashAgg 判定改读 `explain_meta.info`/`cop_info`。

### 修复记录（2026-12-30，ADR-0014 第四批 a）

- `InfoSchema`、`NullAwareAntiJoin`、`RowProjection`、`KeyProjection` 的渲染改读 `explain_meta.info`；InfoSchema 的 memtable 形状判定（PromQL / pattern / predicate）改读结构化元数据，不再读取已移除的 `pushed` 字段。

### 修复记录（2026-12-30，ADR-0014 第四批 e）

- `node_meta` 的 MergeJoin/Apply 渲染、`is_lateral_apply`、递归 CTE lateral Apply 探测/基数估算、DML 去相关标记与 `est_rows` 形态判定改读 `explain_meta.info`；shaped `Apply` 夹具同步改造。

### 修复记录（2026-12-30，ADR-0014 第四批 f）

- `node_meta` 的 Sort/TopN 渲染改读 `explain_meta.info`（缺失时渲染空文案）；TopN 相关的窗口/分区 TopN 探测、TableReader cop TopN 判定、慢日志 cop Limit 判定、投影列改写与 shaped 夹具匹配改读 `explain_meta.info`。

### 修复记录（2026-12-31，ADR-0014 第四批 g）

- `is_lateral_apply`、递归 CTE lateral Apply 探测与 `est_rows`、递归 EXISTS Apply 渲染及 `recursive_lateral_apply_parts`/`recursive_part_est` 改读 `ExplainMeta.apply_form`，不再比较 `explain_meta.info` 文本。

### 修复记录（2026-12-31，ADR-0014 第四批 h）

- `walk_with_parent` 对 `Projection { explain_meta: ExplainMeta { hidden: true, .. }, .. }` 直接递归子计划，替代原 `StarOrderProjection` 剥离分支；其余遍历/估算/单表识别/伪统计判定中的 `Projection | StarOrderProjection` 合并为 `Projection`。

### 修复记录（2026-12-31，ADR-0014 第四批 i）

- `walk_with_parent` 及伪统计判定、`is_pseudo_plan` 改读 `TableReader` 的 `explain_meta.stats_pseudo`；`table_reader`/cop 扫描渲染不再依赖已移除的执行字段。

### 修复记录（2026-12-31，ADR-0014 第四批 j）

- `set_filter_est`、`emit_cop_children` 与 `est_rows_inner` 的 `TableReader` 过滤估计改读/写 `explain_meta.filtered_est`；手算 Selection 标记仍走 `filter_est_marker(explain_meta)`，两类字段不再混用。

### 修复记录（2026-12-31，ADR-0014 第四批 p）

- 删除 `pushed_is_bytes_info`/`bytes_marker`；`explain_selection_info_on`/`explain_pushed_filter` 不再把 `Datum::Bytes` 当作 EXPLAIN 文本覆写。
- `reader_pins_global_partition` 去掉 `pushed` 形参；TableReader/IndexReader 的 cop Selection 渲染、DOT、基数与 `est_rows` 改读 `explain_meta.cop_selection_info`。

### 修复记录（2026-12-31，ADR-0014 第四批 q）

- `node_meta` 的 Selection 渲染改读 `explain_meta.info.as_deref()`；`set_filter_est` 重建 Selection 时克隆完整 `explain_meta`，不再访问已移除的 `filter_info`。

### 修复记录（2026-12-31，ADR-0014 第四批 r）

- `node_meta` 的 Point_Get/Batch_Point_Get access 渲染改读 `explain_meta.handle_unsigned`/`global_index`/`common_handle`，不再访问已移除的展示字段。

### 修复记录（2026-12-31，ADR-0014 第四批 s）

- TableFullScan/IndexReader/IndexLookUpReader 的 access 渲染改读 `explain_meta.partition_names`（原 reader 展示字段已迁入侧车）；`set_filter_est` 重建 `TableReader` 时把侧车分区名写回新侧车。

### 修复记录（2026-12-31，ADR-0014 第四批 t）

- `MergeJoin` 的布局判定、`node_meta` key 标签回退与 `est_rows` 无 key 笛卡尔判定改读 `explain_meta.merge_left_key`/`merge_right_key`。

### 修复记录（2026-12-31，ADR-0014 第四批 u）

- IndexReader/IndexLookUpReader 的 access 渲染（`index_access_cols`/`index_access_with_names`）、`node_meta` 的 `index_fullscan_null_reject_absorbed` 判定改读 `explain_meta.index_columns`。

### 修复记录（2026-12-31，ADR-0014 第四批 v）

- `set_filter_est` 与 `est_rows` 的 `Selection` 分支改读/写 `explain_meta.selection_est`，不再访问已移除的节点字段。

### 修复记录（2026-12-31，ADR-0014 第四批 w）

- `IndexLookUpReader` 的 pinned-global 判定、EXPLAIN 渲染、DOT 子节点输出与 `est_rows` 分支改读 `explain_meta.selection_info`/`probe_selection_info`/`probe_est`。

### 修复记录（2026-12-31，ADR-0014 第四批 x）

- `IndexMerge` 根 Selection 基数、根 estRows 渲染、`est_rows` 分支与 `merge_logical_est` 改读 `explain_meta.index_merge_est`/`probe_est`/`index_merge_logical_est`。

### 修复记录（2026-12-31，ADR-0014 第四批 y）

- `est_rows_inner` 的 `HashJoin`/`MergeJoin` 估算覆写改读 `explain_meta.join_est`，`Projection` 逻辑基数覆写改读 `explain_meta.projection_est`。

### 修复记录（2026-12-31，ADR-0014 第四批 z）

- `est_rows_inner` 的 `HashAgg`/`StreamAgg`/`DistinctUnion`/`IndexJoin`/`UnionScan`/`NullAwareAntiJoin` 分支改读 `explain_meta.agg_est`/`index_join_est`/`union_scan_est`/`null_aware_anti_join_est`；`stream_parent` 的 cop 聚合基数改读 `explain_meta.agg_est`。

### 修复记录（2026-12-31，ADR-0014 第四批 aa）

- `HashJoin` 的 `node_meta` 与 `est_rows_inner` 匹配改为从 `ExplainMeta { info: join_info, .. }` 读取预渲染 join 文案，不再访问已移除的 `join_info` 字段。
