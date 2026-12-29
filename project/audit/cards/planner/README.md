# 包级审计结论：pkg/planner

- **包/层级**：T1 · `pkg/planner`（62 文件 / 119,341 行，含 8 个 explain 生成文件；18 处 DB 名门控）
- **包级结论**：`simulated`（核心 EXPLAIN 路径含 S3 golden 伪装；其余规划为 RBO 简化子集）
- **覆盖**：Wave 1 全部 15 候选 + 补全 >1000 行文件（`rule_having_push_down.rs`、`physical_plans.rs`）；卡片见 `planner/core/*.md`、`planner/cascades/optimize.md`
- **关键发现**：
  - AU-001 / AU-002：`explain.rs` + 7 个 `explain_*.rs` 按 schema 名/SQL 文本返回预录 EXPLAIN（S3/P0）；`stats_fm_sketch` 等展示值与真实执行脱钩。
  - AU-003：Cascades 为 1-group 规则骨架，`maybe_optimize` 结果丢弃，物理计划全靠 RBO。
  - AU-004/013/028：展示元数据混入计划字段/`pushed` 魔法字符串；展示专用 `StarOrderProjection`。
  - AU-009/010/029：ranger 为前缀子集、cop 可下推名单静态化、HAVING 规则用 EXPLAIN 文本估算基数。
  - AU-005/006/007/011：63,946 行 `planbuilder.rs` 单体 + 多处 `SEALDB_NO_*`/`SEALDB_DEBUG_*` 环境变量旁路。
- **Phase 4 证据**：EXPLAIN 实采见 `project/reports/rewrite-audit/phase-4/benchmark-report.md` §4（全表聚合/N+Join 选路差异、范围聚合 EXPLAIN 缺失 `sum` 展示）。
