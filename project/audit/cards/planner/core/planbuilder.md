# 审计卡：pkg/planner/core/planbuilder.rs

- **包/层级**：T1 · `sealdb-planner`（core）
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读 + E2 扫描，Phase 2 / Wave 1）
- **抽样依据**：文件大小（63,946 行，Top 2）、风险信号（16 个 ≥300 行函数、47 处 `SEALDB_*`、3 处 `__sealdb` 合成符号）
- **关联账本**：AU-003, AU-005, AU-006, AU-007

> 说明：本文件体量极大（63,946 行 / 1,025 个 `fn`），本卡为 **Wave 1 首轮定向精读**（风险信号路径 + 规划主入口），非全文件逐行覆盖；完整对照卡将在 Wave 1 后续或拆分到子卡补充。

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/planner/core/planbuilder.go` + `optimizer.go` + `rule_*.go` | `pkg/planner/core/planbuilder.rs`（单文件，含规则编排与大量算子构造） |
| 行数（非测试） | TiDB 对应职责分散在多个包/文件 | 63,946 行（单文件，占 `pkg/planner/core` 相当大比例） |
| 关键类型 | `PlanBuilder`、`LogicalPlan`、`base.LogicalPlan` | `PhysicalPlan`（直接构造物理计划）、`SelectStmt` 等 AST |
| 关键函数 | `buildSelect` → logical plan → `optimize`（Cascades）→ `physicalOptimize` | `build_select` 主链（单函数/整文件内长流程：规则依次 inline 调用；`maybe_optimize("select")` 在 :1620） |
| 调用链 | `session → planner.Build → logical optimize rules → Cascades → physical plan → executor builder` | `session → planbuilder 构造 PhysicalPlan → 内联 RBO 规则序列 → executor builder`（Cascades 分支为空壳，见 `cascades/optimize.md`） |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 数据结构 | 逻辑计划 + 表达式树 + 代价/统计属性 | 直接构造 `PhysicalPlan` 枚举；部分节点用 `est_rows` 等展示字段 | S1/S2 | 逻辑层缺失使规则组合与代价模型扩展受限 |
| 主流程/控制流 | 分阶段：rule-based logical opt → Cascades → physical impl | 单函数内串联 RBO 规则：`push_limit_into_cop` :1595、`refresh_having_agg_est` :1607、`sort_above_subquery_projection` :1614、`finalize_recursive_lateral_cte_output` :1617、`fix_leading_hash_join_shape` :1634 等 | S2 | 规则顺序硬编码在 builder，无规则注册表/代价比较 |
| 错误分支 | 规则失败上报/回退 | 大量 `Option`/`?` 回退；env 开关可绕过部分逻辑 | S1/S2 | 见 §4 |
| 边界语义 | 语义由通用规则保证 | 存在按表/列/语句形态的特化修正（`fix_*`、`patch_*`、`*_shape` 等函数名） | S2 | 部分为对齐 TiDB 展示形状的定向修补 |
| 算法复杂度 | 规则遍历 + memo DP 搜索（CBO） | 线性规则序列 + 模式特化 | S2 | 无 CBO 搜索（AU-003） |

### 2.1 关键信号核实（E1/E2）

- **规模**：63,946 行 / 1,025 个 `fn`；多个函数 ≥300 行（扫描器口径 16 个）。单文件承载 plan builder + 规则编排 + 多种 `fix_*` 形状修补。
- **Cascades 接入**：:1619-1620 注释 `Optional Cascades identity pass (SEALDB_CASCADES=1); RBO plan kept.`，调用 `let _ = crate::cascades::maybe_optimize("select")?;` —— 结果被丢弃，计划仍为 RBO 产物。
- **行为型环境变量开关**（非调试打印，改变规划结果）：
  - `SEALDB_NO_TEMPBAIL` :30836 —— 跳过 temporary table 禁用 IndexMerge 的规则；
  - `SEALDB_NO_RESIDSPLIT` :30979 —— 残留条件不拆分到 root Selection；
  - `SEALDB_NO_GATE` :31008 —— 跳过自动 index merge 的索引数量门控。
  这些开关在正常生产环境默认关闭（走带门控路径），但属于未文档化的行为旁路，且暗示规则仍有对齐调试依赖。
- **其余 44 处 `SEALDB_*`**：基本为 `SEALDB_DEBUG_*` 调试打印（如 `SEALDB_DEBUG_PLAN`、`SEALDB_DEBUG_MV`、`SEALDB_DEBUG_IM`），在规划热路径中直接 `std::env::var(...)` 检查（每次规划/每次调用一次，非逐行，但污染生产路径）。
- **`__sealdb` 合成符号**：扫描命中 3 处；其中一处位于 `explain_table_schema(...).unwrap_or_else(sealdb_expression::current_db_name)` :21253 的展示名拼接（S1），其余需后续子卡定位。

## 3. 性能设计评述（非语言本身）

- **算法/数据结构**：无 Cascades DP 搜索、无代价模型驱动的 access path/join 选择；为规则序列 + 形态特化。复杂查询的计划质量可能显著低于 TiDB CBO。
- **执行模型**：规划阶段单遍构造 `PhysicalPlan`，无逻辑→物理转换开销（快），但以计划最优性为代价；规则应用内联，难以做多规则互斥/代价比较。
- **资源与退化风险**：
  - 单文件 63,946 行、1,025 函数，编译/维护/冲突成本高；
  - 热路径读取 `SEALDB_DEBUG_*` 环境变量（每个 plan 构造多次 `var` 系统调用），在高并发点查下是可观的固定开销（Phase 4 可量化）；
  - 规则无注册/优先级机制，新增能力易侵入主流程。
- **实测证据**：待 Phase 4（TPC-H / sysbench 点查 + `perf`/profile 对比）。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| 单文件 63,946 行 / 1,025 函数承担规划主流程与大量定向修补 | `planbuilder.rs` 全文 | S2 / D11,D12 | P2 | E1+E2 |
| Cascades 调用结果被丢弃，生产走 RBO（与 AU-003 同源） | `planbuilder.rs:1619-1620` | S2 / D3,D4 | P1 | E1 |
| 行为型 env 开关 `SEALDB_NO_TEMPBAIL` / `SEALDB_NO_RESIDSPLIT` / `SEALDB_NO_GATE` | `planbuilder.rs:30836,30979,31008` | S2 / D8,D11 | P2 | E1 |
| 47 处 `SEALDB_*` 读取（多数 `SEALDB_DEBUG_*`）位于规划路径 | `planbuilder.rs`（见 §2.1） | S1 / D11,D7 | P3 | E2+E1（抽样） |

## 5. 结论

- **模块结论**：`simplified`
- **置信度**：中（主入口、Cascades 接入、env 开关已 E1 确认；63,946 行未逐行覆盖，`fix_*` 修补对计划正确性的影响待拆分子卡）
- **未覆盖分支 / 下一步**：
  1. 拆分 Wave 1 后续子卡：`build_select` 主链、IndexMerge 选择 :30800-31050、join 优化/重排调用点、`fix_*` 形状修补清单。
  2. 统计与 TiDB `planbuilder.go` / `optimizer.go` / `rule_*.go` 的规则覆盖对照表。
  3. Phase 4 量化规划路径 `env::var` 开销与 RBO 计划退化案例。

## 6. 修复记录（2026-12-30，AU-006 / AU-007 / AU-010 / AU-011）

- 已删除全部规划热路径 `SEALDB_DEBUG_*`/`SEALDB_DBG_*`/`SEALDB_*_DEBUG` 读取与 stderr 打印（含 `SEALDB_DEBUG_MV`/`IM`/`IM2`/`SORT`/`FOLD`/`PLAN`/`SETOP`/`MEP`/`CAST`/`IDS`/`COERCE`/`GC`/`EXPRJOIN`/`REPART`/`PROJ`/`SCHEMA`/`HINT`/`COL`/`TZ`/`CORR`/`UNION`/`SEMI_INDEX` 等）。
- 已删除行为型 env 旁路：`SEALDB_NO_TEMPBAIL`、`SEALDB_NO_RESIDSPLIT`、`SEALDB_NO_GATE`（AU-006）、`SEALDB_NO_IMWARN`；IndexMerge 门控/残留条件拆分/临时表回退固定走生产默认路径。
- AU-003 的 Cascades 假入口与 `SEALDB_CASCADES` 已在 ADR-0012 中移除；`planbuilder.rs` 不再读取上述环境变量。AU-005 单体规模问题仍 open。

### 修复记录（2026-12-30，ADR-0014 第二批 b）

- `eliminate_max_one_row_plan` / `scalar_max_eq_plan` 的 shaped EXPLAIN-only `Selection` 将 `not(isnull(...))` 文案迁入 `filter_info`，`filter` 改为布尔真值占位，移除 `bytes_info`/`Datum::Bytes` 展示哨兵；所有重建 `Selection` 的递归/改写点透传 `filter_info`。

### 修复记录（2026-12-30，ADR-0014 第二批 c）

- 8 处 shaped/EXPLAIN-only `HashJoin`（`nested_in_dedup_join`、`rewrite_where_quantified_cmp`、`rewrite_where_ne_any_cmp`、`select_list_in_semi_plan`、`exists_having_agg_semi_plan`、`scalar_agg_subquery_apply_plan`、`in_subquery_select_plan`、`count_in_apply_pseudo`/`count_in_apply_hash_join_analyzed`）将 `bytes_info(...)` 展示文本从 `on` 迁入 `join_info`，`on` 改为布尔真值占位；2 处 shaped `MergeJoin` 移除 `on` 的重复展示 Bytes（`info` 字段承载）。

### 修复记录（2026-12-30，ADR-0014 第三批 a）

- `mark_prefix_lookup` 不再向 `IndexLookUpReader.pushed` 写入 `PREFIX_INDEX|` Bytes 哨兵，改为设置 `explain_meta.prefix_index = true`；`set_lookup_partial_marker` 透传 `explain_meta`。

### 修复记录（2026-12-30，ADR-0014 第三批 b）

- 13 处 shaped `Apply` 的展示 Bytes（`apply`/`apply_info`）从 `filter` 移除，改为布尔真值占位，展示文案由 `info: Some(String)` 承载；3 处 shaped `HashJoin` 的 `on` 展示 Bytes 迁入 `join_info: Some(String)`，`on` 保留可执行等值/真值占位。

### 修复记录（2026-12-30，ADR-0014 第三批 c）

- `limit_reader` 与有序 index-join build 不再写 `COP_LIMIT|…`/`COP_LIMIT_SEL|…` pushed 标记，改为 `IndexReader.explain_meta.cop_limit`（`CopLimitMeta::Limit`/`Selection`）；`ordered_join_build` 改读结构字段，所有 `IndexReader` 重建路径透传 `explain_meta`。

### 修复记录（2026-12-30，ADR-0014 第三批 d）

- `set_lookup_partial_marker` 改为把 `(desc, prefix_col, prefix_len)` 写入 `IndexLookUpReader.explain_meta.partial_order`，不再写 `KEEP_ORDER_PARTIAL|…` Bytes 哨兵；递归改写 Selection/Projection/SelectLock/CTE 时透传。

### 修复记录（2026-12-30，ADR-0014 第三批 e）

- `global_index_agg_plan`/`pin_global_partition_read` 不再生成 `TID_SEL|…`/`TID_SEL_INFO|…` pushed 标记：写入 `IndexReader.explain_meta.tid_sel`（或 `tid_sel_info`），删除闲置 `with_pushed`；`set_index_range_keep_order` 读取结构化 `tid_sel` 后转 `KEEP_ORDER_SEL`。

### 修复记录（2026-12-30，ADR-0014 第三批 f）

- 4 处 shaped 读计划与 `set_index_range_keep_order`/窗口索引有序路径不再写 `KEEP_ORDER*` Bytes 哨兵，改为设置 `explain_meta.keep_order`（含 `pseudo`/`desc`/`selection`）；`set_merge_join_keep_order_desc` 翻转结构化 `desc`；GLOBAL pin 有序读将 `_tidb_tid` 选择写入 `keep_order.selection`；limit/cop-limit/filter-projection 判定改读结构字段。

### 修复记录（2026-12-30，ADR-0014 第三批 g）

- `annotate_partial_stats` 改为 `partial_stats_meta` 返回结构化 `PartialSelMeta`；`rewrite_col_tables` 与 index-join 外部访问覆盖不再写 `PARTIAL_SEL|…` Bytes 标记，改为填入 `TableReader.explain_meta.partial_sel`（`pushed: None`）；`TableReader` 字面量构造补齐 `explain_meta` 并透传。

### 修复记录（2026-12-30，ADR-0014 第三批 h）

- shaped 读计划与 `rule_predicate_push_down` 的 IndexReader 推算不再写 `FILTER_EST|…` Bytes 标记，改为填入 `explain_meta.filter_est`（`pushed: None`）；`plan_has_selective_filter` 识别结构化 filter 估算。

### 修复记录（2026-12-30，ADR-0014 第四批 b）

- `DistinctUnion`/`Window`/`Shuffle` 构造与重建点（集合去重聚合、窗口入口、并发 shuffle、join 重排、谓词下推）改为写入并透传 `explain_meta.info`，不再在计划节点保存展示 `info` 字段。

### 修复记录（2026-12-30，ADR-0014 第四批 a）

- `InfoSchema`/`NullAwareAntiJoin`/`RowProjection`/`KeyProjection` 的预渲染展示文案与表达式列表从计划执行字段迁入 `explain_meta.info`；所有构造点、重建点（`push_inner_null_reject`/`refine_null_reject_scan_est`/`inject_inner_join_null_reject`/`fill_join_est_rows` 等）与 EXPLAIN 夹具同步更新。
- `InfoSchema.skip_rows` 在构造点显式初始化为 `false`，`pushed` 展示文本不再由执行器解析。

### 修复记录（2026-12-30，ADR-0014 第四批 c）

- `IndexJoin`/`UnionScan`/`SelectLock` 的构造与重建点（join 提示/分片/有序/半连接/EXPLAIN 形状构造、NULL 拒绝注入、行数缩放与填充、dirty-read UnionScan 包装与谓词追加、global pin 透传、`push_agg_to_cop`/`decorrelate_where_subqueries`/`set_lookup_partial_marker`、`apply_lock`）不再写入计划节点的 `info` 字段，改为传入 `explain_meta: ExplainMeta { info: Some(..), .. }`；`UnionScan` 的 filter 文本读取改用 `explain_meta.info`。

### 修复记录（2026-12-30，ADR-0014 第四批 d）

- `HashAgg`/`StreamAgg` 的构造/重建/透传点（`push_inner_null_reject`、`push_agg_to_cop`、`walk` 估算、CTE seed 展开、lateral probe 列号改写、`lateral_probe_output_columns`、`HashAgg` 字面量构造）改读写 `explain_meta`（`info`/`cop_info`）；cop 聚合判定改用 `explain_meta.cop_info.is_some()`。

### 修复记录（2026-12-30，ADR-0014 第三批 i）

- `max_min_elimination`/`max_min_collate_elimination` 与 `InjectProjBelowSort` 不再写 `MINMAX_SEL|…`/`MINMAX_TOPN|…`/`TOPN_PUSH|…` Bytes 标记，改为填入 `explain_meta.topn_push`（`pushed: None`）；前两者保留既有 `explain_meta`。

### 修复记录（2026-12-30，ADR-0014 第三批 j）

- decided range 探测、Range/Index Selection 包装与 DML cop Projection+Selection 不再写 `RANGE:`/`RANGE_PSEUDO:`/`RANGE_SEL|…`/`COP_PROJ_SEL|…` Bytes 标记，改为填入 `explain_meta.range`/`explain_meta.cop_proj_sel`（`pushed: None`）；`plan_has_selective_filter` 改读结构化 range 字段。

### 修复记录（2026-12-30，ADR-0014 第三批 k）

- 相关子查询 `EXISTS … LIMIT` probe 与标量子查询 shaped 读计划不再写 `DATA_LIMIT_SEL|…` Bytes 标记，改为填充 `explain_meta.data_limit_sel`（`pushed: None`）；假想 TiFlash shaped 读计划不再写 `HYPO_MPP_TIFLASH` Bytes 标记，改为 `explain_meta.hypo_mpp_tiflash = true`。

### 修复记录（2026-12-30，ADR-0014 第三批 l）

- `push_limit_into_lookup_probe` 与 `apply_limit_scan_scale` 不再向 `probe_selection_info` 编码 `PROBE_LIMIT|offset|count|sel`，改为写入 `explain_meta.probe_limit`；残余 probe Selection 保持原样，`probe_selection_has_filter` 简化为非空判断。

### 修复记录（2026-12-30，ADR-0014 第三批 m）

- `cop_output_projection_inner` 与 JSON cop Projection 路径不再向包装 `Projection.exprs` 写入 `COP_PROJ|…`，改为把列表挂到 reader 的 `explain_meta.cop_projection`；删除 `cop_projection_marker`，`explain_marker` 标记目录归零。

### 修复记录（2026-12-30，ADR-0014 第四批 e）

- 所有 `MergeJoin`/`Apply` 构造与重建点（merge join 组合/重排、shuffle 包装、行数缩放/填充、谓词下推改写、semi-join/quantified Apply、lateral、DML 去相关标记、shaped 计划夹具）改读写/透传 `explain_meta`；`has_lateral_apply`、量化 ALL projection 与 DML marker 判定读 `explain_meta.info`。

### 修复记录（2026-12-30，ADR-0014 第四批 f）

- 所有 `Sort`/`TopN` 构造与重建点（排序/窗口/分页/聚合与 union 包装、行数缩放/填充、隐藏/注入排序键、semi-join 与谓词下推重建、max/min 消除等）改为写入或透传 `explain_meta`（`info` 保存原 `by_info` 文案）；shaped Sort/TopN 夹具同步改造。

### 修复记录（2026-12-31，ADR-0014 第四批 g）

- 构造 `CARTESIAN inner join` / `CARTESIAN semi join` / `CARTESIAN inner join, other cond:` 的 `Apply` 时设置对应 `ApplyForm`；`wrap_quantified_all_projection`、`recursive_lateral_cte_name` 与 `has_lateral_apply` 改按 `ApplyForm` 判别；Apply 透传重建改为整体传递 `explain_meta`。

### 修复记录（2026-12-31，ADR-0014 第四批 g·半连接与谓词下推）

- `rule_semi_join.rs`：量化比较/递归 ALL/无去相关 EXISTS 的 `Apply` 构造设置 `ApplyForm`，`rewrite_semi_join_ctx`/`rewrite_semi_join_agg` 透传完整 `explain_meta`。
- `rule_predicate_push_down.rs`：lateral `Apply` 下推匹配改用 `ApplyForm::CartesianInner`，重建保留完整 `explain_meta`。

### 修复记录（2026-12-31，ADR-0014 第四批 h）

- 删除 `StarOrderProjection` 变体后，原隐藏星号列重排投影构造点改为 `Projection { est_rows: None, explain_meta: ExplainMeta { hidden: true, .. } }`；`remap_union_arm_projection` 合并单一 `Projection` 分支并透传 `explain_meta`；静态/动态分区 dropped-INL 合并按 `explain_meta.hidden` 剥离隐藏投影；`self_join_star_projection` 的可见投影剥离增加 `!explain_meta.hidden` 守卫，空等值 `MergeJoin(TableDual×2)` 的隐藏星号投影不再被剥后重包为可见去重 Projection。
- 所有 `Projection` 构造点补齐并透传 `explain_meta`，NULL 拒绝注入、join 估算填充、agg 消除、缩窄/回填等重建路径保留侧车；其余 `Projection | StarOrderProjection` 合并匹配与 session/explain 遍历统一为 `Projection`。

### 修复记录（2026-12-31，ADR-0014 第四批 i）

- 所有 `TableReader` 构造/重建点将 `stats_pseudo` 写入 `explain_meta.stats_pseudo` 并整体透传 `explain_meta`；`rule_predicate_push_down`/`rule_having_push_down`/`rule_inject_extra_projection`/`rule_semi_join` 的 `TableReader` 模式匹配通过嵌套 `ExplainMeta { stats_pseudo, .. }` 保留原局部绑定与基数估算行为。

### 修复记录（2026-12-31，ADR-0014 第四批 j）

- 所有 `TableReader` 构造/重建点将过滤基数写入 `explain_meta.filtered_est` 并透传完整 `explain_meta`；`apply_outer_access` 与空值拒绝估计直接读写侧车字段，模式匹配臂通过嵌套 `ExplainMeta { filtered_est, .. }` 保留原局部绑定。

### 修复记录（2026-12-31，ADR-0014 第四批 p）

- shaped `TableReader`/`IndexReader` 构造点（`correlated_decided_index_topn`、`exists_order_limit_index_apply_plan`、`scalar_order_limit_select_list_apply_plan`、`count_in_apply_merge_join_analyzed`、`count_in_apply_stream_agg`）不再用 `bytes_info(...)` 写 `pushed`，改为写入 `explain_meta.cop_selection_info`；删除 `bytes_info`/`plan_marker_text`。
- `plain_pushed_selection` 简化，`max_min_elimination`、`set_index_range_keep_order`、`pin_global_partition_read`、`mark_prefix_lookup` 改读 `explain_meta.cop_selection_info`/`keep_order`/`tid_sel*`；`expr_text_with_numeric_cast` 改用 `tidb_scalar_explain_for_table` 渲染投影标量表达式。

### 修复记录（2026-12-31，ADR-0014 第四批 r）

- 全部 `PointGet`/`BatchPointGet` 构造点把 `handle_unsigned`/`common_handle`/`global_index` 写入 `explain_meta`；`set_batch_point_order`、`lock_point_get`、`apply_lock` 等重建点透传完整侧车；`rule_predicate_push_down` 的 PointGet/BatchPointGet 下推重建同步透传。

### 修复记录（2026-12-31，ADR-0014 第四批 s）

- 全部 reader（`TableReader`/`IndexReader`/`IndexLookUpReader`）构造、模式匹配与重建点改为把 `partition_names` 放在 `explain_meta.partition_names` 中读写或透传；含整结构 `explain_meta` 绑定的规则臂通过本地 `partition_names` 副本保持原语义；常量构造写入 `ExplainMeta::default()` 的空值。

### 修复记录（2026-12-31，ADR-0014 第四批 t）

- 全部 `MergeJoin` 构造、模式匹配与重建点把 `left_key`/`right_key` 迁入 `explain_meta.merge_left_key`/`merge_right_key`；`wrap_merge_join_shuffle`、`scale_plan_rows`、DML/半连接/形计划路径同步迁移，无 key 场景保留默认空串。

### 修复记录（2026-12-31，ADR-0014 第四批 u）

- 全部 `IndexReader`/`IndexLookUpReader` 构造、模式匹配与重建点把 `index_columns` 迁入 `explain_meta.index_columns`；重建臂绑定/回填侧车列名，shaped 与列名型构造点同步写入侧车。

### 修复记录（2026-12-31，ADR-0014 第四批 v）

- 全部 `Selection` 构造、模式匹配、重建与行数缩放点把 `est_rows` 迁入 `explain_meta.selection_est`，透传重建保留完整侧车；shaped 夹具与 `rule_join_reorder` 测试夹具移除旧字段。

### 修复记录（2026-12-31，ADR-0014 第四批 w）

- 全部 `IndexLookUpReader` 构造、模式匹配与行数缩放点把 `selection_info`/`probe_selection_info`/`probe_est` 迁入 `explain_meta`；透传重建保留完整侧车，拥有值的重建臂先克隆所需字段；shaped 夹具同步迁移至 `ExplainMeta`。

### 修复记录（2026-12-31，ADR-0014 第四批 x）

- 5 处 `IndexMerge` 构造点把根/探测/逻辑估算迁入 `explain_meta`；`strip_embedded_merge_limit` 直接透传完整侧车，不再单独搬运 `est_rows`/`probe_est`/`logical_est`。

### 修复记录（2026-12-31，ADR-0014 第四批 y）

- 全部 `Projection`/`HashJoin`/`MergeJoin` 构造、模式匹配与重建点把 `est_rows` 迁入 `explain_meta.projection_est`/`join_est`；`HashJoin` 构造点补齐 `explain_meta` 侧车，规则透传保留完整元数据，shaped 夹具同步迁移。

### 修复记录（2026-12-31，ADR-0014 第四批 z）

- 全部 `HashAgg`/`StreamAgg`/`IndexJoin`/`UnionScan`/`DistinctUnion`/`NullAwareAntiJoin` 构造与模式匹配把 `est_rows` 迁入 `explain_meta.agg_est`/`index_join_est`/`union_scan_est`/`null_aware_anti_join_est`；重建点透传完整侧车，cop 聚合拆分与 union-scan 估计保留更新后的基数。

### 修复记录（2026-12-31，ADR-0014 第四批 aa）

- 全部 `HashJoin` 构造、模式匹配与重建点把 `join_info` 迁入 `explain_meta.info`；模式匹配同时绑定 `ExplainMeta.info`，规则重建（null-reject、agg 下推、limit 缩放、谓词下推、半连接/外层连接改写、行数估计）保留原展示文案。

### 修复记录（2026-12-31，ADR-0014 第四批 ab）

- 新增 `stamp_index_seek_ranges`：在规划收尾遍历最终计划，为每个 `IndexReader`/`IndexLookUpReader` 预计算结构化 `seek_ranges`。有效选择复刻原执行器语义（语句 WHERE + 本地 join ON 合取、生成列替换、跨表排序规则冲突过滤），范围与 `access_range::index_key_ranges`/`index_key_parts` 一致；无范围时写入单个全索引扫描区间。
- CTE 节点按自身 `WITH` 定义（`seed_select` / `set_rest` / `recursive_arm`）重建子语句上下文再向下 stamp，避免外层最终 stamp 使用外层 SELECT 覆盖或漏掉嵌套 CTE 内的 reader；SetOpr 计划按 `Union` 臂顺序用各臂 SELECT 分别 stamp。
- 全部 index reader 构造/重建点补齐 `seek_ranges`（中间置 `None`，最终统一 stamp），消除执行阶段对 AST 的范围重推。
