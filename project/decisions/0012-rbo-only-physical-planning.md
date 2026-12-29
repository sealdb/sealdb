# ADR-0012: 物理计划选择明确为 RBO-only（Cascades 骨架退出生产入口，AU-003）

- 状态：accepted
- 日期：2026-12-30
- 决策者：SealDB 审计修复
- 关联：`reports/rewrite-audit/rewrite-audit-report.md` §5.4 第 3 步；`audit/ledger.md` AU-003（并覆盖 AU-007 的 `SEALDB_CASCADES` 热路径 env 读数）；`audit/cards/planner/cascades/optimize.md`；AU-003 推荐分支“或明确移除 Cascades 入口并只保留 RBO（避免假接口）”

## 背景

重写保真审计（AU-003）发现 `pkg/planner/cascades` 是形式骨架，而非真实优化器：

- `optimize(root)` 仅以固定字符串 `"select"` 的 FNV 哈希构造 **1 个 group / 1 条 GroupExpr** 的 memo，随后运行 4 条按字符串 fingerprint 匹配的空壳规则（`EliminateTrueSelection` / `EliminateFalseSelection` / `DeduplicateGroupExprs` / `JoinToApply` stub）与空壳 `ImplementationRules` / `EnforcerRules`。
- `PlanBuilder` SELECT 路径有 **28 处** `let _ = crate::cascades::maybe_optimize("select")?;`——结果被丢弃、不改变任何返回计划；每处还绕行一次 `cascades_enabled()` → `std::env::var("SEALDB_CASCADES")` 热路径读取（叠加 AU-007）。
- `maybe_optimize` 默认短路，`SEALDB_CASCADES=1` 时也只产出 `OptimizeResult` 统计后丢弃，属于“假接口”：调用方/读者可能误以为存在 CBO。
- 生产物理计划全部由 `pkg/planner/core` 的 RBO 规则流水线产生；部分规则使用统计估计做**局部**选择（如 HashJoin build/probe 侧按估行选择、ranger 范围估行），但没有代价模型搜索。

审计卡 `planner/cascades/optimize.md` §5 的收口项要求在 `project/` 中登记 RBO-only 决策并补 ADR 链接；路线图 §5.4 第 3 步允许“实现真实 CBO/Cascades 或明确 RBO-only 决策”。

## 决策

1. **v1 物理计划选择明确为 RBO-only**：`pkg/planner/core` 的规则流水线是唯一生产优化器。RBO 规则内部允许用统计估行做局部决策（join 侧选择、基数/选择性估计、access path 选择），但不承诺全局代价搜索。
2. **移除 Cascades 生产入口与运行时开关**：删除 `planbuilder.rs` 中全部 28 处 `maybe_optimize("select")` 调用与注释；删除 `optimize.rs` 的 `maybe_optimize`、`cascades_enabled` 及 `SEALDB_CASCADES` 环境变量读取；`pkg/planner/cascades/mod.rs` 不再导出二者。
3. **保留参考骨架但编译门控**：`pkg/planner/cascades` 仅在 crate 单元测试（`cfg(test)`）或显式 feature `cascades-scaffold` 下编译（`pkg/planner/lib.rs`、`pkg/planner/Cargo.toml`），不进入生产构建与公共 API（`sealdb-planner` 默认不导出 `cascades`）。其文件命名与 TiDB `pkg/planner/cascades` 保留映射，便于后续真正实现 CBO 时对照。
4. **未来 CBO 的前置条件**：若后续引入真实代价搜索，需同时具备统计 v2 与持久化（AU-022）、代价模型（`plan_cost` 系列）接入 access path 选择、memo 的 group/等价类与逻辑属性、真实 transformation/implementation/enforcer 规则集，并以新 ADR **supersede 本 ADR**；不允许以继续扩展空壳 stub 的方式“假装 CBO 已接入”。

## 后果

### 正面

- 消除生产规划路径上的死代码调用与 `std::env::var("SEALDB_CASCADES")` 热路径 env 读取（28 处调用点 → 0）；`PlanBuilder` 各分支不再携带“调用 Cascades 后丢弃结果”的误导代码。
- 默认生产构建不再编译/导出 559 行空壳优化器模块，公共 API 不再提供会静默无效果的 `maybe_optimize` 假入口。
- RBO-only 成为**显式、可审计的架构决定**：审计项 AU-003 从“未决简化”转为“已接受设计边界”，后续评估 CBO 时可直接引用本 ADR 前置条件。

### 负面 / 代价

- 复杂多表连接/多索引场景仍缺少代价驱动的全局计划搜索，可能出现次优计划（审计报告 §4 已记录该保真差距）；本 ADR 接受该边界，不把“补齐 CBO”伪装为本轮修复。
- `cascades-scaffold` 仍保留空壳规则与单测（仅 reference），未来真正实现 CBO 时需整体改写或替换。
- `project/reports/rewrite-audit/phase-0/baseline.json` 等历史扫描/分析产物中仍会出现 `SEALDB_CASCADES` 字样（历史快照，不回写）。

## 备选方案

| 方案 | 结论 |
|---|---|
| 本轮直接实现完整 CBO/Cascades（memo 等价类、代价模型、规则集） | XL（1–2 月），且受限于统计 v2 子集与持久化（AU-022）和代价模型未接入，无法在单轮给出可信验证；拒绝，改为显式 RBO-only 决策 |
| 保留 `SEALDB_CASCADES` 开关与恒等调用（仅补文档说明是 stub） | 继续保留“假接口”和热路径 env 读取，违反 AU-003/AU-007 修复目标；拒绝 |
| 彻底删除 `pkg/planner/cascades` 全部文件 | 丢失 TiDB 文件名映射与已有单测参考，不利于后续 CBO 对照；改为编译门控的 reference scaffold，拒绝删除 |
| 把 `cascades` 做成默认开启但恒等的 pass | 仍误导调用方且增加规划开销；拒绝 |

## 验证方式

- `cargo check -p sealdb-planner --all-targets` 与 `cargo clippy -p sealdb-planner --all-targets -- -D warnings` 通过（默认构建不包含 `cascades`）。
- `cargo check -p sealdb-planner --features cascades-scaffold --all-targets` 与对应 clippy 通过（参考骨架仍可编译）。
- `cargo test -p sealdb-planner`：65/65 通过（`cascades` 参考骨架剩余单测仍执行，原 `test_maybe_optimize_respects_flag` 随假入口删除）。
- 静态检查：`rg -n "maybe_optimize|cascades_enabled|SEALDB_CASCADES" pkg tests --glob '*.rs'` 无生产命中（仅 `pkg/planner/cascades` 自身文档/测试注释）。
- `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`（RBO 计划输出零变化，移除的调用为恒等 pass）。

## 实现结果（2026-12-30）

- `pkg/planner/core/planbuilder.rs`：删除 28 处 `let _ = crate::cascades::maybe_optimize("select")?;` 与其中 1 处前导注释。
- `pkg/planner/cascades/optimize.rs`：删除 `cascades_enabled` / `maybe_optimize` 及 `SEALDB_CASCADES` 读取，文件头改为 reference scaffold 并引用 ADR-0012；删除 `test_maybe_optimize_respects_flag`。
- `pkg/planner/cascades/mod.rs`：导出列表移除 `cascades_enabled` / `maybe_optimize`。
- `pkg/planner/lib.rs`：`pub mod cascades` 改为 `#[cfg(any(test, feature = "cascades-scaffold"))]`。
- `pkg/planner/Cargo.toml`：新增 feature `cascades-scaffold = []`（默认关闭）。
- 验证：`cargo fmt --all`、`cargo clippy -p sealdb-planner --all-targets -- -D warnings`（默认与 `--features cascades-scaffold`）、`cargo test -p sealdb-planner` 65/65、`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`、`python3 project/scripts/audit_gate.py` PASS。
- 账本/文档：`audit/ledger.md` AU-003 标记 `fixed`；`audit/cards/planner/cascades/optimize.md` 追加 §6；报告 §5.4 第 3 步与 `status-report.md` / `progress.md` 同步。

## 参考

- `project/audit/cards/planner/cascades/optimize.md`
- `project/audit/ledger.md`（AU-003、AU-007、AU-022）
- `project/reports/rewrite-audit/rewrite-audit-report.md` §5.4
- `pkg/planner/cascades/`、`pkg/planner/core/planbuilder.rs`、`pkg/planner/lib.rs`
