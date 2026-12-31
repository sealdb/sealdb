# 审计卡：pkg/planner/core/rule_semi_join.rs

- **包/层级**：T1 · `sealdb-planner`（core）
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读，Phase 2 / Wave 1）
- **抽样依据**：文件大小（3,712 行）、风险信号（`current_db_name` 3 处、`__sealdb` 1 处、`SEALDB_*` 1 处）
- **关联账本**：无（确认 S0/S1；不登记为 S3）

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/planner/core/rule_semi_join.go`（及 decorrelate 相关规则） | `pkg/planner/core/rule_semi_join.rs` |
| 行数（非测试） | — | 3,712 |
| 关键类型 | `LogicalPlan`、`LogicalApply`、`LogicalSemiJoin` | `PhysicalPlan`（Apply / HashJoin / Selection 等）、`QuantifiedCmpExpr`、`ExistsExpr` |
| 关键函数 | `decorrelateSemiJoin`、`buildSemiJoin` | 递归 CTE / 量化比较 / EXISTS 子查询去相关构造（如 `build_recursive_arm_plan`、`explain_*` 辅助） |
| 调用链 | `planbuilder → 子查询去相关规则 → semi/anti join 逻辑计划 → 物理实现` | `planbuilder → rule_semi_join → PhysicalPlan（直接带 est_rows 与 explain info）` |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 数据结构 | 逻辑计划节点 + 表达式树 | 直接构造含展示信息的 `PhysicalPlan` 枚举 | S1 | RBO 直接产物理计划（与 Cascades 卡一致） |
| 主流程/控制流 | 子查询去相关 → Apply → Semi/Anti Join 重写 + 代价比较 | 针对 EXISTS/IN/量化比较/递归 CTE 的模式化构造 | S2 风险（待后续 E1 全量精读） | 本轮确认 `current_db_name()` 三处仅用于 EXPLAIN 字符串 |
| 错误分支 | 不满足去相关条件回退 Apply | 多个 `?` 返回 `None` 回退 | S1 | — |
| 边界语义 | 空值/相关列语义由 Apply 语义保证 | `corr_in_rec` 等分支区分递归/相关输出列 `Column#11..20` | S1/S2 | 输出列编号硬编码依赖 TiDB 固定规划顺序，见 §4 |
| 算法复杂度 | 规则遍历计划树 | 模式匹配 + 计划构造 | S1 | — |

### 2.1 风险信号核实（E1）

- `current_db_name()` 出现在 :1277、:1592、:3261：均为拼接 EXPLAIN 中的 `{schema}.{table}.{column}` 字符串（如 :1277-1279 的 `info` 文本、:1592 的 `seed_plan` Projection 名称、:3261-3267 的列显示名），**不是行为门控**，不构成 S3。
- 硬编码 `Column#11/12/13`（非递归）、`14/15/16`（递归）、`18/19/20`（相关递归）依赖 TiDB 逻辑计划 id/列分配顺序（:1288-1295），属于对 TiDB 内部编号的固定假设，存在 S2 简化风险：当 SealDB 实际列编号不同时，EXPLAIN 字符串可能与计划不一致。
- 文件内未发现 DB 名/SQL 文本门控分支；`SEALDB_DEBUG_SEMI_INDEX`（:2378）是调试打印开关，不影响结果。
- **EXPLAIN 字符串塞入表达式 AST**：多处把 EXPLAIN `info` 字符串作为 `ExprNode::Value(Datum::Bytes(...))` 放入 `HashJoin.on`（:397, :1181, :1934, :2225, :2511, :2562, :2678）或 `Selection.filter`（:1201）等可执行字段；`explain.rs:19195` 与 `executor/builder.rs:7783` 再按字节内容识别/剥离。同时 `IN_REWRITE_MARKER = "__SEALDB_IN_REWRITE__"`（:1661）与 `NOT_IN_MARKER = "__NOT_IN__"`（:1656）是跨 planner→executor 的合成哨兵。这类“展示层数据混入执行 IR”的设计使物理计划的表达语义依赖字符串哨兵，属于 D1/D2/D8 的显著结构偏差（见 AU-004）。

## 3. 性能设计评述（非语言本身）

- **算法/数据结构**：子查询去相关（惰性物化 CTE、semi join、Apply 消除）与 TiDB `decorrelateSemiJoin` 的规则思路同类；SealDB 直接构造物理计划，省去逻辑→物理两阶段，但失去代价选择。
- **执行模型**：生成 `PhysicalPlan::HashJoin` / `Apply` 等节点由后续 executor 执行，本文件不涉及批式/并发差异。
- **资源与退化风险**：硬编码列编号是展示层风险而非执行风险；去相关覆盖面（递归 CTE 特化路径）是否覆盖 TiDB 泛化规则需后续精读确认。
- **实测证据**：无（Phase 4 待做）。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| `current_db_name()` 仅用于 EXPLAIN 字符串拼接（S1，不登记 S3） | `rule_semi_join.rs:1277,1592,3261` | S1 / D1,D8 | P3（备注） | E1 |
| 递归/相关子查询输出列硬编码 `Column#11..20`，依赖 TiDB 编号假设 | `rule_semi_join.rs:1288-1295` | S2 风险 / D8,D11 | P2 | E1 |
| 展示信息（EXPLAIN info）以 `Value(Bytes)` 塞入 `HashJoin.on` / `Selection.filter` 等执行字段，并由 executor 识别哨兵 | `rule_semi_join.rs:397,1181,1191-1194,1201,1934,2225,2511,2562,2678`；`explain.rs:19195`；`executor/builder.rs:7783` | S2/S3 / D1,D2,D8 | P1 | E1 |
| 跨层合成哨兵常量 `__SEALDB_IN_REWRITE__` / `__NOT_IN__` 承担执行语义标记 | `rule_semi_join.rs:1656-1661`；`executor/builder.rs:7783` | S2 / D1,D8 | P2 | E1 |

## 5. 结论

- **模块结论**：`simplified`（局部列编号硬编码；行为门控式 S3 未发现）
- **置信度**：中（已精读风险信号周边与递归 CTE 分支；3,712 行未逐行覆盖，`__sealdb`/`SEALDB_*` 命中位置待补）
- **未覆盖分支 / 下一步**：
  1. 定位文件中 `__sealdb` 与 `SEALDB_*` 命中行并判断是否影响规划结果。
  2. 与 TiDB `rule_semi_join.go` / `decorrelate.go` 做完整规则清单对照（去相关覆盖面）。

## 6. 修复记录（2026-12-30，AU-007）

- 已删除 `SEALDB_DEBUG_SEMI_INDEX` 调试打印开关；文件不再读取调试 env。
- AU-004 的 EXPLAIN 字符串塞入 `HashJoin.on`/`Selection.filter` 与哨兵常量仍 open。

### 修复记录（2026-12-30，ADR-0014 第二批 a）

- `rewrite_apply` 构造 `HashJoin` 时不再向 `on` 追加 `Bytes(NOT_IN_MARKER)`、`Bytes("__SEALDB_IN_REWRITE__")` 或 `semi_join_explain_info` 展示文本；`NOT_IN_MARKER` 仅在内部 `SemiSpec.on` 上持有，规划出口剥离后写入 `HashJoin.not_in`，`in_rewrite` 与 `join_info` 同步结构化；删除 `pub const IN_REWRITE_MARKER`。
- 仍 open：`SemiSpec.on` 的展示 Bytes 覆盖（CTE EXISTS、CARTESIAN semi/anti、quantified compare）、OR-IN 形状的 `Selection.filter` 展示 Bytes 与其余 shaped plan 构造。

### 修复记录（2026-12-30，ADR-0014 第二批 b）

- `rewrite_or_in_left_outer_semi` 的 marker `Selection` 不再把 `or(..., Column#N)` 文本写入 `filter` Bytes 哨兵：渲染文案写入 `filter_info`，`filter` 改为可执行 AST（outer 分支与 marker 列的逻辑 OR）；`rewrite_semi_join_ctx`/`rewrite_semi_join_agg`/`with_scan_count` 重建 `Selection` 时透传 `filter_info`。
- 仍 open：`SemiSpec.on` 的展示 Bytes 覆盖（CTE EXISTS、CARTESIAN semi/anti、quantified compare）、`pushed` 标记家族与其余展示字段外移。

### 修复记录（2026-12-30，ADR-0014 第二批 c）

- `SemiSpec` 新增 display-only 字段 `explain_info: Option<String>`；`cartesian_exists_spec`/`from_exists_cte`/`from_in`（CARTESIAN、常量 other-cond、通用路径）不再把展示 Bytes 以 `LogicAnd` 追加到 `on`，改为写入 `explain_info`；`rewrite_apply` 构造 `HashJoin` 时将其写入 `join_info`（否则回退等值键渲染）。
- `rewrite_or_in_left_outer_semi` 的 `HashJoin` 展示文案写入 `join_info`，`on` 改为布尔真值占位；删除 merge-join / null-aware / `not_in_keys_not_null` 中跳过展示 Bytes 的分支。
- 仍 open：`pushed` 标记家族与其余展示字段外移。

### 修复记录（2026-12-30，ADR-0014 第三批 n）

- `SemiSpec` 新增 `not_in: bool` 结构化标志；`try_semi_spec` 不再向 `SemiSpec.on` 追加 `Bytes("__NOT_IN__")`，`rewrite_apply`/`not_in_keys_not_null`/`null_aware_anti_from_spec` 改读标志；删除 `NOT_IN_MARKER`、`is_not_in_marker`、`not_in_marker`，规划层不再生成 `__NOT_IN__` 哨兵。

### 修复记录（2026-12-30，ADR-0014 第四批 c）

- `rewrite_semi_join_ctx`/`rewrite_semi_join_agg` 重建 `IndexJoin` 时改为透传 `explain_meta`，不再直接复制 `info` 执行字段。

### 修复记录（2026-12-30，ADR-0014 第四批 d）

- `rewrite_semi_join_ctx`/`rewrite_semi_join_agg` 重建 `HashAgg`/`StreamAgg` 时改为透传 `explain_meta`，不再复制 `info`/`cop_info` 执行字段。

### 修复记录（2026-12-30，ADR-0014 第四批 e）

- `rewrite_semi_join_ctx`/`rewrite_semi_join_agg` 透传 `MergeJoin`/`Apply` 的 `explain_meta`；量化比较/无去相关 EXISTS/递归 EXISTS Apply 与 merge join 构造改为 `ExplainMeta { info: Some(..), .. }`。

### 修复记录（2026-12-30，ADR-0014 第四批 f）

- `rewrite_semi_join_ctx` 重建 `Sort`/`TopN` 时从 `explain_meta.info` 取出 `by_info`，递归改写子节点后回填 `ExplainMeta { info: Some(by_info), ..Default::default() }`；shaped semi/quantified 计划中的 `Sort`/`TopN` 构造同步改为 `ExplainMeta`。

### 修复记录（2026-12-31，ADR-0014 第四批 g）

- `rewrite_semi_join_ctx`/`rewrite_semi_join_agg` 改为整体透传 `explain_meta`；量化比较/递归 ALL/无去相关 EXISTS 的 `Apply` 构造设置 `ApplyForm::CartesianInnerOtherCond`/`CartesianSemi`。

### 修复记录（2026-12-31，ADR-0014 第四批 h）

- 删除 `StarOrderProjection` 变体匹配；`Projection` 重建臂改为绑定并透传 `explain_meta`，半连接改写不再丢失隐藏投影标记。

### 修复记录（2026-12-31，ADR-0014 第四批 i）

- `TableReader` 的 `stats_pseudo` 改读/写 `explain_meta.stats_pseudo`；重建臂通过嵌套模式绑定或整体透传 `explain_meta`，保留伪统计基数路径。

### 修复记录（2026-12-31，ADR-0014 第四批 j）

- `TableReader` 的 `filter_est` 改读/写 `explain_meta.filtered_est`；重建与缩放路径保留过滤基数估计。

### 修复记录（2026-12-31，ADR-0014 第四批 s）

- `rule_semi_join` 中 reader 重建点改为透传/读写 `explain_meta.partition_names`，不再引用已移除的 reader 节点字段。

### 修复记录（2026-12-31，ADR-0014 第四批 t）

- 两处 `MergeJoin` 构造把 join key 标签写入 `explain_meta.merge_left_key`/`merge_right_key`，不再使用已移除的节点字段。

### 修复记录（2026-12-31，ADR-0014 第四批 u）

- reader 构造点把 `index_columns` 写入 `explain_meta.index_columns`，不再使用已移除的节点字段。

### 修复记录（2026-12-31，ADR-0014 第四批 v）

- `Selection` 模式匹配与重建点改为透传/读写 `explain_meta.selection_est`，保留半连接行数估算语义。

### 修复记录（2026-12-31，ADR-0014 第四批 x）

- `NOT NULL` 过滤缩放改为修改 `explain_meta.index_merge_est`/`index_merge_logical_est`，去重聚合的 logical input 估算改从侧车读取。

### 修复记录（2026-12-31，ADR-0014 第四批 y）

- `Projection`/`HashJoin`/`MergeJoin` 半连接匹配与重建改为读写/透传 `explain_meta.projection_est`/`join_est`；`rewrite_or_in_left_outer_semi` 提前构造侧车估算，避免移动 `plan` 后再借用。

### 修复记录（2026-12-31，ADR-0014 第四批 z）

- `HashAgg`/`StreamAgg`/`IndexJoin`/`DistinctUnion`/`NullAwareAntiJoin` 半连接匹配与重建改为读写/透传 `explain_meta.agg_est`/`index_join_est`/`null_aware_anti_join_est`。

### 修复记录（2026-12-31，ADR-0014 第四批 aa）

- 半连接 `HashJoin` 的展示文案改由 `explain_meta.info` 承载与透传，`rewrite_semi_join_agg` 的等值半连接 `info.is_none()` 判定保持原语义。
