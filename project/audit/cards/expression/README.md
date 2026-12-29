# 包级审计结论：pkg/expression

- **包/层级**：T1 · `pkg/expression`（19 文件 / 18,269 行）
- **包级结论**：`simplified`
- **覆盖**：`evaluator.rs`（15,400 生产行）定向精读；`datum.rs` 归 `cards/types/datum.md`
- **关键发现**：
  - AU-008（已修复）：用户变量/TRIM/INTERVAL 等通过 `__SEALDB_*` 合成函数传递改写语义；已注册表化并禁止用户直调（1305），折叠规则改用 `is_fold_barrier`/`is_interval_function`，AST `restore` 还原 MySQL 语法且不泄漏合成名。
  - AU-019：collation/charset/时区等会话态经线程局部隐式发布（`evaluator.rs:568-621`）。
  - AU-007：求值热路径含 `SEALDB_DEBUG_*` env 读取。
  - D11：15,400 行单文件集中分派（内建函数按字符串匹配），Wave 1 抽样 3 个 >=300 行函数。
- **Phase 4 证据**：`sample` profile 中 `show_variable_kind`/`resolve_show_variable` 与解析器 `keyword_at` 进入每语句热路径（`phase-4/sealdb_point_sample.txt`）；`SELECT VERSION()` 缺失（AU-034，E5）。
