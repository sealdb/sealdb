# 审计卡：pkg/planner/cascades（Cascades 优化器骨架）

- **包/层级**：T1 · `sealdb-planner`（`cascades`）
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读，Phase 2 / Wave 1）
- **抽样依据**：包级覆盖（`cascades` 目录整体仅 559 行且文档自述 stub）
- **关联账本**：AU-003

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/planner/cascades/optimize.go` | `pkg/planner/cascades/optimize.rs` |
| 包行数 | Cascades 框架 + memo + 大量 transformation/implementation/enforcer 规则（数千至上万行） | 559 行（17 个 `.rs`，多个文件 4–18 行） |
| 关键类型 | `Memo`、`Group`、`GroupExpr`、`TaskScheduler`、`LogicalOptimizer` | `Memo`、`Group`、`GroupExpr`（stub）、`TaskScheduler`（stub）、`OptimizeResult` |
| 关键函数 | `optimize()`、`ExecuteOptimize()` | `cascades_enabled()`、`optimize(root: &str)`、`maybe_optimize()` |
| 调用链 | `planner → cascades optimize → memo 探索/规则 → 物理计划` | `PlanBuilder` :1620 `maybe_optimize("select")` → 构造单 group memo → 跑空壳规则 → **丢弃结果，保留 RBO 计划** |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 数据结构 | Memo 以 group/groupExpr 保存逻辑表达式、属性、代价 | `Memo { groups: Vec<Group> }`，只有一个 group/expr，fingerprint 来自字符串 `"select"` 的 FNV 哈希（`optimize.rs:35-43, 65-73`） | S2（stub） | 仅形式存在 |
| 主流程/控制流 | `optimize()` 驱动 explore/implement/enforce 迭代并产出最优计划 | `optimize()` 仅 seed 1 个 memo、`run_explore`、`apply_all` 四个空壳/占位规则，返回 `OptimizeResult` 后**调用方丢弃** | S2 | 生产实际仍是 RBO（`planbuilder.rs:1619` 注释与 `let _ =` 均明示） |
| 规则集合 | 数十条 transformation/implementation/enforcer 规则 | 4 条：`EliminateTrueSelection` / `EliminateFalseSelection` / `DeduplicateGroupExprs` / `JoinToApply`（规则内部按字符串 fingerprint 匹配；`JoinToApply` 自述 stub match only） | S2 | 见 `transformation_rules.rs:14-36`、`rule_type.rs:7` |
| 错误分支 | optimize 失败返回错误并影响计划生成 | `maybe_optimize` 即使出错也只返回给 `let _ =`，被忽略 | S2/S4 风险 | 不会影响主计划，但也意味着 CBO 未接入 |
| 边界语义 | CBO 默认生效，由统计信息驱动代价选择 | 仅 `SEALDB_CASCADES=1/true` 时启用，且默认关闭；启用后也不改变计划 | S2 | 环境变量开关 |

## 3. 性能设计评述（非语言本身）

- **算法/架构差异**：TiDB 物理计划来自 Cascades CBO（代价模型 + 统计信息 + 规则搜索）；SealDB 全量走 RBO，`cascades` 为占位骨架。这是**优化器设计层面最大的简化**，直接影响 join reorder、索引选择、算子选择路径与代价模型落地。
- **执行模型**：`maybe_optimize` 默认短路，无运行时代价；开启后也只做 O(1) 字符串哈希与 4 条空规则，不产生计划变化。
- **资源与退化风险**：RBO 无法基于统计信息在复杂多表连接/多索引场景选择低代价计划，可能出现嵌套循环/全表扫描退化；`plan_cost` / `plan_cost_ver2` 文件存在但未驱动物理选择。
- **实测证据**：待 Phase 4 用 TPC-H/多表 join 对比 EXPLAIN 与耗时；当前从 `planbuilder.rs:1619` 与 `optimize.rs:35-50` 已确认 CBO 不参与选型（E1）。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| Cascades 为形式骨架，不改变计划；生产计划由 RBO 产生 | `pkg/planner/cascades/optimize.rs:35-54`、`pkg/planner/core/planbuilder.rs:1619-1620`、各 stub 文件 | S2 / D3,D4 | P1 | E1 |
| 多个 Cascades 子模块自述 `stub`（memo/task/rule/stringer/base） | `pkg/planner/cascades/**` 多个文件头注释 | S2 / D1,D3 | P2 | E1 |
| `maybe_optimize("select")` 以固定字符串而非真实计划树种子 memo，结果被 `let _ =` 丢弃 | `planbuilder.rs:1620`、`optimize.rs:35-43` | S2 / D3,D4 | P1 | E1 |

## 5. 结论

- **模块结论**：`simplified`（偏向 `missing-deferred` 的形式占位实现；RBO 为已声明的设计简化）
- **置信度**：高（源码注释、调用点、规则实现均直接证实 Cascades 不参与计划决策）。
- **未覆盖分支 / 下一步**：
  1. 核对 `plan_cost.rs` / `plan_cost_ver2.rs` 是否被 RBO 用于 access path 选择（Wave 1 后续）。
  2. 在 `project/` 设计文档中核实 RBO-only 是否为已登记决策；若是，补 ADR 链接；若非，升级为 P0 路线图项。
  3. Phase 4 用多表 join + 统计信息差异用例量化 RBO 与 TiDB CBO 的计划/耗时差距。
## 6. 修复记录（2026-12-30，ADR-0012）

- **决策分支**：按路线图 §5.4 第 3 步选择“明确 RBO-only 决策”，见 [ADR-0012](../../../decisions/0012-rbo-only-physical-planning.md)。
- **移除假入口**：`pkg/planner/core/planbuilder.rs` 删除全部 28 处 `let _ = crate::cascades::maybe_optimize("select")?;`（结果原本即被丢弃，计划输出零变化）；`pkg/planner/cascades/optimize.rs` 删除 `maybe_optimize`、`cascades_enabled` 及 `SEALDB_CASCADES` 环境变量读取。
- **编译门控**：`pkg/planner/lib.rs` 中 `pub mod cascades` 改为 `#[cfg(any(test, feature = "cascades-scaffold"))]`，`pkg/planner/Cargo.toml` 增加默认关闭的 `cascades-scaffold` feature；默认生产构建不再编译/导出一组空壳优化器 API。
- **保留参考**：memo/task/rule 文件与单测保留在 crate 测试和 `cascades-scaffold` feature 下，作为 TiDB 文件名映射参考；`test_maybe_optimize_respects_flag` 随假入口删除。
- **验证**：`cargo check/clippy -p sealdb-planner --all-targets`（默认与 `--features cascades-scaffold`）通过；`cargo test -p sealdb-planner` 65/65；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **状态**：AU-003 标记 `fixed`；未来真实 CBO/Cascades 需以新 ADR supersede ADR-0012，并依赖统计 v2/持久化（AU-022）与代价模型接入。
