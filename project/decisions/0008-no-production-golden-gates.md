# ADR-0008: 生产路径禁止金样门控（去模拟化基线）

- 状态：accepted
- 日期：2026-12-29
- 决策者：SealDB 审计修复
- 关联：`rewrite-audit.md` §2/§4/§5.2；`audit/ledger.md` AU-001、AU-002、AU-018；`reports/rewrite-audit/rewrite-audit-report.md` §5.3/§5.4；requirements R7（金样不得污染生产语义）

## 背景

TiDB v8.5.8 重写保真审计（只读，Phase 0–5）发现生产可达的 S3 金样驱动路径：

- `pkg/session/session.rs:1883-1913` 在规划前无条件调用 4 个 `casetest` 拦截器（`hint_casetest`、`integration_casetest`、`rule_join_reorder_casetest`、`join_reorder_through_projection`），按 schema 名 + SQL 文本返回预录 `EXPLAIN` 或伪造错误，并在执行后覆盖 `warnings`；4 个 `*_data.txt` 共 12,441 行 / ~1.19 MB 经 `include_str!` 编入生产二进制（AU-018，P0）。
- `pkg/planner/core/explain.rs` 与 7 个 `explain_*.rs`（8 文件合计约 40,342 行）在通用 `EXPLAIN` 渲染前后按 schema 名（`current_db_name()` 26 处）与 SQL 文本返回预录 TiDB `EXPLAIN` 行，`EXPLAIN ANALYZE` 亦存在静态覆盖与硬编码 `num_rpc:1`（AU-001/002，P0）。

这些路径使“行为对齐账本”（255 套件 / 246 green）无法单独证明规划器/执行器的通用实现正确，且任意用户创建同名 schema 即可能触发预录输出。

## 决策

1. **生产路径禁止金样门控**：`pkg/` 生产代码（非 `#[cfg(test)]`）不得按 schema 名、SQL 文本、注释或会话变量返回预录结果/计划/错误/警告；不得以 `include_str!` 将测试金样数据编入生产二进制。
2. **金样夹具测试专用化**：上述 4 个 `casetest` 拦截器与 7 个 `explain_*.rs` 的预录表迁出生产模块，收敛为测试/夹具 harness（`#[cfg(test)]` 或独立测试 crate）；依赖它们的集成套件改为真实执行对拍，或在测试目录内显式标注为 fixture-only 并保留其原始 TiDB 金样来源。
3. **扫描器门禁化**：`project/scripts/audit_scan.py` 的 `db_gates` / `schema_const_gates` / `include_str_files` 规则纳入 CI 或审计回归门禁；生产代码新增命中须在 `audit/ledger.md` 登记并经 ADR 豁免。
4. **展示与执行解耦**：`EXPLAIN` 输出只由真实 `PhysicalPlan` 与运行时统计生成；禁止将展示元数据以魔法字符串/哨兵写入执行字段（与 AU-004/013/028 的清理方向一致）。

## 后果

### 正面

- 行为对齐证据恢复可信：套件通过不再依赖同名 schema 触发的预录输出。
- 生产二进制移除约 1.2 MB 金样数据与 8 个 explain 夹具模块的隐式分支。
- 后续去模拟化（执行器流式化、DDL 异步化、真实分布式 Cop/MPP）有可验证的基线。

### 负面 / 代价

- 4 个依赖拦截器的 casetest 套件与 7 个 explain 夹具覆盖的 EXPLAIN 形状断言将失败或退化；需真实规划器/渲染补齐，或暂时标记为 fixture-only 并从“行为等价”分母中区分。
- 需要回归 255 套件并同步 `manifest.json` / `status-report.md` / `progress.md`。

## 备选方案

| 方案 | 结论 |
|---|---|
| 保留拦截器但默认关闭、仅测试 env 开启 | 仍存在生产可达开关且可被用户 schema 名触发；不满足“行为等价证据可信”，拒绝 |
| 仅删除 `override_warnings`，保留 EXPLAIN 预录 | 核心计划正确性仍不可证，仅缓解表象；拒绝 |
| 延期到下一功能波 | 与 P0 定级冲突（AU-001/002/018），且 P1 性能/正确性修复会被 S3 噪声掩盖；拒绝 |

## 验证方式

- `rg -n 'current_db_name\(\)|const .*DB.*: &str|include_str!' pkg --glob '*.rs'` 仅命中登记项且无测试 schema 名常量。
- `python3 project/scripts/audit_scan.py --rust-root . --tidb-root <tidb> --json /tmp/audit.json` 的 `db_gates` / `schema_const_gates` / `include_str_files` 生产命中清零（或仅剩已豁免项）。
- 集成套件重跑结果与 `manifest.json` 状态一致；`audit/ledger.md` 中 AU-001/002/018 推进至 `fixed`（或拆分残余项）。

## 实现结果（2026-12-29）

- `pkg/session` 删除 4 个 casetest 拦截器及 4 个 `*_data.txt`（`hint_casetest`、`integration_casetest`、`rule_join_reorder_casetest`、`join_reorder_through_projection`），生产路径不再编译内嵌金样；改为 `QueryFixtureHook`（`pkg/session/test_hooks.rs`，仅 `test-hooks` feature 启用）。
- `pkg/planner/core` 删除 8 个 `explain_*.rs` 模块与 `explain_tpch_data.txt`，移除 `planbuilder.rs` 中 2,326 行按 schema 名命中的静态计划覆盖；改为 `ExplainFixtureHook` / `PlanFixtureHook`（`pkg/planner/core/test_hooks.rs`，仅 `test-hooks` feature 启用），并在 `explain.rs` 移除 `current_db_name()` 门控。
- 所有历史夹具集中到独立测试 crate `tests/integrationtest/src/fixtures/`（`hint_casetest`、`integration_casetest`、`rule_join_reorder_casetest`、`join_reorder_through_projection`、7 个 explain 夹具、schema explain patches、`plan_overrides.rs`），由集成测试 harness 显式安装 hook；测试数据只存在于测试 crate。
- 扫描器 `SCHEMA_CONST_RE` 过滤内部标记常量（`SEALDB_*`、`DB_PREFIX`、`__sealdb_*`），新增 `project/scripts/audit_gate.py` 并在 CI `rust` job 执行；当前门禁结果：`db_gates=0 schema_const_gates=0 include_str_files=0`。
- 验证：`cargo fmt --all`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --exclude sealdb-integrationtest`（49 个测试 binary 全绿）、`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。

## 参考

- `project/rewrite-audit.md`
- `project/audit/ledger.md`
- `project/reports/rewrite-audit/rewrite-audit-report.md`
- `project/audit/cards/session/casetest_fixtures.md`、`project/audit/cards/planner/core/explain.md`
