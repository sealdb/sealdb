# 包级审计结论：pkg/statistics

- **审计日期**：2026-12-29（Phase 2 / Wave 3）
- **规模**：6 个 `.rs` 文件、4,786 行（`range_est.rs` 1,643、`pseudo.rs` 1,600+）
- **Cards**：`range_est.md`

## 包级结论：`faithful`（范围内）

- `range_est.rs` 高度对齐 TiDB `planner/cardinality` 的 stats v2 范围估计（直方图插值、索引键编码、fix control #47400、pseudo stats 独立模块）；范围为 v2 子集、CMSketch/相关性延后属 S2 完整性差异（AU-022）。

## 修复记录（2026-12-30，ADR-0013 / AU-022）

- 统计持久化从单 KV blob `mstats` 改为每表键 `mtabstats:<db>\0<table>`（载荷含 `dropped` 软删除标记），`Handle` 维护 dirty/removed 队列，`Domain::persist_stats` 单事务提交增量写入/删除；旧 `mstats` 快照启动时一次性迁移删除；集成 harness 同步清除前缀键。
- `tidb_analyze_version` 从 Domain 全局 `AtomicU64` 改为 session sysvar → 语句线程局部发布；`AnalyzeExec` 读取会话值。
- 删除 `SEALDB_DEBUG_EST` 调试 env 读取与 stderr 输出；残余为 CMSketch/相关性等 stats v2 完整估计子集，以及 `LOCK STATS`/extended stats/FM sketch 元数据未纳入分表持久化。
