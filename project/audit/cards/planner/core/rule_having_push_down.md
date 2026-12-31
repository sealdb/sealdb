# 审计卡：pkg/planner/core/rule_having_push_down.rs

- **包/层级**：T3 · `sealdb-planner`
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读，Phase 2 补全覆盖）
- **抽样依据**：>1000 生产行（1,209 行）；文件头 “for EXPLAIN parity”
- **关联账本**：AU-013, AU-029

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/planner/core/rule_predicate_push_down.go`（`PushSelDownAggregation`、`pushDownHaving`）+ `pkg/planner/core/rule_aggregation_push_down.go` | `pkg/planner/core/rule_having_push_down.rs`（1,261 行） |
| 关键函数 | `PushSelDownAggregation`、`splitHaving`、`pushDownSelThroughAgg`、`WrapCastForAggArgs` | `apply_having_push_down`（:14）、`resolve_having_aliases`（:145）、`split_having`（:499）、`push_through_agg`（:818）、`inject_avg_group_projection`（:669）、`wrap_having_output_projection`（:788）、`refresh_having_agg_est`（:895）、`agg_over_join_est`（:870） |
| 目的 | 规则改写降低聚合输入；估算由统一基数框架（`deriveStats`）计算 | 文件头 :2-3 自述：“Also injects TiDB avg cast Projection + output remapping Projection **for EXPLAIN parity** (`agg_predicate_pushdown` suite)” |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 规则本身 | 把 HAVING 中可下推谓词推到聚合下方（`PushSelDownAggregation`），保留残余 | `split_having`（:499）→ `pushable` / `residual`；group-by 列谓词与 DNF 可提取分支下推（`extract_pushable_dnf` :576、`can_push_through_agg` :529、`cols_in_group_by` :650） | S1 | 核心算法对齐 |
| 输出/类型投影 | TiDB 在 `WrapCastForAggArgs`（planner）中为 sum/avg 参数包 cast，真实执行需要 | 通过 `inject_avg_group_projection`/`wrap_having_output_projection` 注入**为对齐 EXPLAIN 输出**的 Projection，甚至注释说明判断逻辑针对 EXPLAIN 形状（:43-50） | **S2/S3 边界** / D8 | 投影同时承担执行列重排与 EXPLAIN 形状对齐 |
| 基数估计 | `deriveStats` 统一按算子公式计算 | **直接解析 `info` 文本字符串**：`agg_over_join_est(info: &str, ...)`（:870-892）用 `info.split("group by:")` 数分组列，再对 `est *= 0.8` 逐组缩放；`apply_having_push_down` :49 `let agg_est = below_est * 0.8;` 写死默认因子 | **S2/S3** / D4,D8 | 基数从展示用 `info` 字段反解，属于“展示文本驱动优化决策”，与 TiDB 统计推导架构不同；`refresh_having_agg_est`（:895）在语句构建末尾再刷新 |
| EXPLAIN 标记感知 | — | `is_reader_marker(expr)`（:281-284）判断 `pushed` 中是否为 `Bytes` 字面量（即 AU-013 的 EXPLAIN 标记）；`reader_input_est`（:251-279）用 `filter_est` / `stats_pseudo` 等展示字段推导基数 | S2 / D2,D8 | 优化器规则显式依赖“被偷渡进执行字段的展示标记” |
| “对齐 EXPAIN 的排序” | — | :37-42 按 TiDB EXPLAIN 顺序排序 pushable，并右结合化 OR（注释 “TiDB EXPLAIN lists simple comparisons before OR conjuncts / Right-associate OR for TiDB or(a, or(b, c)) ExplainInfo”） | **S3 倾向** / D8 | 规则顺序/表达式结合性由 EXPLAIN 字符串形状驱动而非语义等价变换 |
| `agg_over_join_est` 因子 | 0.8 为 TiDB 默认选择率（`defaultSelectivity` 0.8 对 NDV 步骤） | 与 TiDB 数值一致，但 `group by:` 文本格式源自 EXPLAIN | S1/S2 | 数值巧合/移植，但来源是字符串解析 |
| `is_covering_column_or`/`filter_selectivity` | TiDB selectivity 框架 | 自实现 `filter_selectivity`（:373）与 `cmp_selectivity`（:359）等选择率近似 | S2 / D4 | 与 `pkg/statistics` 有重叠，可能不一致 |

### 2.1 关键信号核实（E1）

- 文件头 :1-3 “for EXPLAIN parity (`agg_predicate_pushdown` suite)”。
- :49 `let agg_est = below_est * 0.8;`。
- :281-334 `is_reader_marker`/`merged_reader_est` 读取 `pushed` 中的 `Bytes` 标记。
- :870-892 `agg_over_join_est(info: &str, ...)` 从 `info` 文本解析 `group by:` 列数。
- :895 `refresh_having_agg_est` 末尾重算。

## 3. 性能设计评述（非语言本身）

- **字符串解析驱动估算**：`agg_over_join_est` 每聚合节点对 `info` 字符串 `split`，规则链中反复执行（`refresh_having_agg_est` 又遍历整棵树刷新一次），开销 O(计划节点数 × info 长度)，比 TiDB 直接读 `stats` 字段慢且脆弱（列名含 `, ` 或 `group by:` 字面量时计数错误）。
- **选择率近似与统计包分叉**：`filter_selectivity`/`cmp_selectivity` 与 `pkg/statistics/pseudo.rs` 的 `filter_rows` 并存，基数可能不一致。
- **投影注入**：为 EXPLAIN 形状插入 Projection 会增加执行期行搬运（虽小），且 `StarOrderProjection` 等展示/执行混合节点增加复杂度（见 `physical_plans.md`）。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| 基数估计直接解析 EXPLAIN `info` 文本（`split("group by:")`）而非统计框架 | `rule_having_push_down.rs:870-892` | S2/S3 / D4,D8 | P2 | E1（AU-029） |
| `apply_having_push_down` 硬编码 `agg_est = below_est * 0.8`、`filter_selectivity` 自实现近似 | `rule_having_push_down.rs:49,359-413` | S2 / D4 | P2 | E1 |
| 规则按 TiDB EXPLAIN 展示顺序对谓词排序、OR 右结合化 | `rule_having_push_down.rs:37-42` | S3 倾向 / D8 | P2 | E1 |
| 注入 avg cast/输出重映射 Projection 以对齐 EXPLAIN 形状 | `rule_having_push_down.rs:1-3,669,788` | S2 / D8 | P2 | E1 |
| 规则显式识别 `pushed` 中的 EXPLAIN Bytes 标记 | `rule_having_push_down.rs:281-334` | S2 / D2,D8 | P2 | E1 |

## 5. 结论

- **模块结论**：`simplified`（核心下推逻辑 S1，但估算/对齐部分 S2/S3 倾向）
- **置信度**：高（关键函数 E1）
- **未覆盖分支 / 下一步**：对比同一查询 TiDB 与 SealDB 的 HAVING 基数与计划差异（Phase 4）；核查 `info` 字符串列数解析的边界（`group by:` 出现在表达式文本）。

## 6. 修复结果（2026-12-30，ADR-0011）

- **已修复**：
  - 基数估计不再解析 EXPLAIN `info` 文本：`agg_over_join_est(group_count, child)` 的分组数来自 `SelectStmt.group_by.len()`，因子复用 `sealdb_statistics::pseudo::SELECTION_FACTOR`（`GROUP_NDV_RATE`），`refresh_having_agg_est(plan, group_count)` 由 `planbuilder.rs:1610` 传入；`inject_avg_group_projection` 从 SELECT 列表聚合表达式取函数名而非 `info.contains("funcs:…")`。
  - 私有 `filter_selectivity`/`cmp_selectivity` 近似删除：`pushable_sel` 复用 `explain::filter_selectivity` 与 `sealdb_statistics::pseudo::selectivity`（保留 covering-OR 9990/10000 ranger 合并语义）。
  - 规则内 EXPLAIN 展示排序（`sort_by_key`）与 OR/AND 右结合化（`normalize_or_right`/`compose_*_right`）删除，展示顺序统一由 `explain_selection_info_on`/`explain_or_chain`/`explain_and_chain` 渲染。
- **仍残留（转 AU-013/AU-028 跟踪）**：`is_reader_marker` 对 `pushed` Bytes 展示标记的识别；`aggregate_output_columns` 从 `funcs:` 文本解析聚合输出列号；avg cast/输出重映射 Projection 的 EXPLAIN 形状对齐逻辑仍在本规则内。
- **验证**：新增 2 个规则单测（`pushable_selectivity_reuses_pseudo_model`、`agg_over_join_est_uses_structural_group_count`）；`sealdb-planner` 66/66、`agg_predicate_pushdown` 与 memory 全量 255/255 通过；`ledger.md` AU-029 标记 `fixed`。

### 修复记录（2026-12-30，ADR-0014 第四批 d）

- `HashAgg`/`StreamAgg` 的重建/估算路径（`push_through_agg`、`refresh_having_agg_est`、`set_agg_est`、`set_reader_filtered_est`）改为透传 `explain_meta`；cop 聚合判定改用 `explain_meta.cop_info.is_some()`；`aggregate_output_columns` 与 `inject_avg_group_projection` 改从 `explain_meta.info` 读取聚合文案（文本解析待后续结构化）。

### 修复记录（2026-12-30，ADR-0014 第四批 f）

- `refresh_having_agg_est` 重建 `Sort`/`TopN` 时从 `explain_meta.info` 取出 `by_info`，递归刷新子节点后写回 `ExplainMeta { info: Some(by_info), ..Default::default() }`，保留原排序展示文案。

### 修复记录（2026-12-31，ADR-0014 第四批 h）

- 删除 `StarOrderProjection` 变体匹配；4 处 `Projection` 重建臂改为绑定并透传 `explain_meta`。

### 修复记录（2026-12-31，ADR-0014 第四批 i）

- `TableReader` 的 `stats_pseudo` 改读/写 `explain_meta.stats_pseudo`；重建臂通过嵌套模式绑定或整体透传 `explain_meta`，保留伪统计基数路径。

### 修复记录（2026-12-31，ADR-0014 第四批 j）

- `TableReader` 的 `filter_est` 改读/写 `explain_meta.filtered_est`；重建与缩放路径保留过滤基数估计。

### 修复记录（2026-12-31，ADR-0014 第四批 v）

- `Selection` 重建与 having 估算路径改读/写 `explain_meta.selection_est`，透传其余侧车字段。

### 修复记录（2026-12-31，ADR-0014 第四批 y）

- `Projection` 匹配与重建改为绑定/回填 `explain_meta.projection_est`，透传其余侧车字段。

### 修复记录（2026-12-31，ADR-0014 第四批 z）

- `HashAgg`/`StreamAgg` 的 HAVING 推平、`refresh_having_agg_est`/`set_agg_est`/`set_reader_filtered_est` 改读写/透传 `explain_meta.agg_est`，重建时保留更新后的聚合基数。
