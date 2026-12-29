# ADR-0011: HAVING 下推估算与 EXPLAIN 文本解耦（AU-029）

- 状态：accepted
- 日期：2026-12-30
- 决策者：SealDB 审计修复
- 关联：`reports/rewrite-audit/rewrite-audit-report.md` §5.4 第 2 步；`audit/ledger.md` AU-029（并涉及 AU-013/AU-028 边界）；`audit/cards/planner/core/rule_having_push_down.md`；ADR-0008 决策 4

## 背景

重写保真审计发现 `pkg/planner/core/rule_having_push_down.rs`（AU-029）在优化规则内耦合展示文本：

- `agg_over_join_est(info: &str, child)` 用 `info.split("group by:")` / `split(", funcs:")` 解析渲染后的 EXPLAIN `info` 文本，统计 GROUP BY 操作数后逐个乘 `0.8` 估算基数；`apply_having_push_down` 写死 `let agg_est = below_est * 0.8`。
- `inject_avg_group_projection` 通过 `old_info.contains("funcs:avg")` 等字符串探测决定注入的聚合函数名。
- 规则内自实现 `filter_selectivity`/`cmp_selectivity`/`is_covering_column_or` 近似（与 `pkg/statistics/pseudo.rs`、`pkg/planner/core/explain.rs` 的统计模型重复且不一致，如等值选择率取 1/3 而非 TiDB 伪统计 1/1000）。
- 规则按“TiDB EXPLAIN 展示顺序”对下推谓词 `sort_by_key`，并就地 `normalize_or_right` 右结合化 OR / `compose_cnf_right` 右结合化 AND；这些形状本应由 EXPLAIN 渲染器负责。
- 规则显式识别 `pushed` 中 EXPLAIN Bytes 标记（`is_reader_marker`）反推基数，属于 AU-013 的展示标记混入执行字段问题。

## 决策

1. **基数只来自语句结构与共享统计模型**：`rule_having_push_down.rs` 不再解析 `info` / `cop_info` 等渲染文本做任何估算或分支判断。GROUP BY 操作数取 `SelectStmt.group_by.len()`（显式传递到 `set_agg_est` / `refresh_having_agg_est`），聚合函数名取语句 SELECT 列表的聚合表达式，NDV 步长复用 `sealdb_statistics::pseudo::SELECTION_FACTOR`。
2. **选择率统一走共享实现**：`pushable_sel` 先处理 covering-OR（TiDB ranger 合并为 `(MinNotNull, MaxValue)`，9990/10000），其余依次调用 `explain::filter_selectivity`（布尔折叠/cast/JSON/IN）与 `sealdb_statistics::pseudo::selectivity`（列范围/DNF 合并），删除规则内的私有近似函数。
3. **展示顺序属于渲染器**：优化规则保持语义等价的原始表达式树，不按 EXPLAIN 展示顺序排序或重组 AND/OR。展示排序与右结合由 `explain_selection_info_on`（CNF 排序）与 `explain_or_chain`/`explain_and_chain`（右深链渲染）负责。
4. **保留边界**：`pushed` 中 EXPLAIN Bytes 标记的识别仍受 AU-013/AU-028 影响；`aggregate_output_columns` 仍需从聚合 `info` 的 `funcs:` 段解析输出列号（`PhysicalPlan` 聚合节点尚无结构化输出列元数据）。这些在 AU-028/AU-013 中跟踪，本 ADR 不扩大范围。

## 后果

### 正面

- HAVING 下推基数与规划器其余位置共享同一伪统计模型，消除 `Eq/Ne` 等值 1/3 等偏差与重复维护。
- 规则不再因 `info` 文本格式变化（列名含 `, ` / `group by:` 字面量）而错误计数；`sum`/`avg` 等聚合注入前的判空节点形状不再被过度包裹。
- 优化规则输出不再被 EXPLAIN 展示形状污染，展示格式化统一收敛到 EXPLAIN 渲染器。

### 负面 / 代价

- 依赖展示顺序的断言若在渲染器遗漏排序会暴露；当前由 `agg_predicate_pushdown` 与 memory 全量 255 套件回归覆盖。
- `pushed` Bytes 标记与 `PhysicalPlan` 展示字段的彻底拆分（AU-013/AU-028）尚未完成，仍需后续 ADR/重构。

## 备选方案

| 方案 | 结论 |
|---|---|
| 仅在 `agg_over_join_est` 内加缓存或修正 split | 仍由展示文本驱动优化，违反 ADR-0008 决策 4，拒绝 |
| 保留私有选择率近似，仅改常量注释 | 与统计包分叉持续存在，等值/OR 基数不一致，拒绝 |
| 直接在规则内继续做 EXPLAIN 形状归一化 | 把展示逻辑留在优化器，与“分离展示与执行”方向相反，拒绝 |

## 验证方式

- `rule_having_push_down.rs` 单测：`pushable_selectivity_reuses_pseudo_model`（交集/覆盖 OR/等值点范围）、`agg_over_join_est_uses_structural_group_count`（按显式分组数逐组乘因子、非 join 返回 `None`）。
- `./tests/integrationtest/run-tests.sh -s memory -t agg_predicate_pushdown` 通过。
- `cargo test -p sealdb-planner`、`cargo clippy -p sealdb-planner --all-targets -- -D warnings` 通过。
- `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。

## 实现结果（2026-12-30）

- `pkg/planner/core/rule_having_push_down.rs`：删除私有 `filter_selectivity`/`cmp_selectivity`/`is_cmp_op`/`cmp_column_name` 与 `agg_over_join_est(info, child)` 的 `split("group by:")` 解析；`pushable_sel` 复用 `explain::filter_selectivity` 与 `sealdb_statistics::pseudo::selectivity`；`agg_over_join_est(group_count, child)` 与 `GROUP_NDV_RATE`（=`pseudo::SELECTION_FACTOR`）改由 `SelectStmt.group_by.len()` 驱动，`refresh_having_agg_est(plan, group_count)` 签名同步（`planbuilder.rs:1610` 调用点）；`inject_avg_group_projection` 从 select 列表聚合表达式读取函数名；移除规则内 `sort_by_key`/`normalize_or_right`/`compose_cnf_right`/`compose_dnf_right`，改由 EXPLAIN 渲染器保证展示顺序与右结合；新增 2 个单测。
- 验证：`cargo fmt --all`、`cargo test -p sealdb-planner`、`cargo clippy -p sealdb-planner --all-targets -- -D warnings`、`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- 账本/文档：`audit/ledger.md` AU-029 标记 `fixed`（残余 `pushed` 标记/聚合输出列解析注明归入 AU-013/AU-028）；`audit/cards/planner/core/rule_having_push_down.md` 与报告同步。

## 参考

- `project/audit/cards/planner/core/rule_having_push_down.md`
- `project/audit/ledger.md`（AU-029）
- `project/decisions/0008-no-production-golden-gates.md`
- `pkg/planner/core/rule_having_push_down.rs`、`pkg/planner/core/explain.rs`、`pkg/statistics/pseudo.rs`
