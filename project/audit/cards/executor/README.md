# 包级结论卡：sealdb-executor（Wave 2 抽样）

- **包/层级**：T1 · `pkg/executor`
- **审计日期**：2026-12-29
- **覆盖文件**：Wave 2 全部 7 个候选（`builder.rs`、`insert.rs`、`show.rs`、`join/apply.rs`、`cop_client.rs`、`distsql.rs`、`aggregate/agg_hash_executor.rs`）
- **关联账本**：AU-004, AU-007, AU-012 ~ AU-017

## 包级结论：`simplified`（默认单机同步全量物化执行模型）

| 维度 | 观察 | 判定 |
|---|---|---|
| 执行模型 | 31 个 `impl Executor` 中 16 个使用 `emitted` 一次性模式：`open()` 全量物化 `Vec<Vec<Datum>>`，`next()` 一次返回单个 Chunk | S2 / D5 |
| 并行 | IndexLookUp/IndexMerge/HashAgg 无并发 worker；Apply 并发由 `SEALDB_APPLY_CONCURRENCY` 默认关闭 | S2 / D5,D7 |
| 分布式 | 默认本地 KV 扫描；`SEALDB_USE_COP_RPC=1` 走真实 Cop RPC（真实 handle/错误传播/Region 重试），`SEALDB_USE_BATCH_COP`/`SEALDB_USE_MPP` 显式返回 1235（ADR-0015） | 已修复 / D6 |
| 计划—执行边界 | 执行器依赖计划节点预计算的范围/过滤；展示侧字段已按 ADR-0014 清理 | 已改善 / D2,D8 |
| 语义对齐 | errno、strict 模式、ODKU/REPLACE、AUTO_RANDOM、SHOW CREATE TABLE 等细节对齐意识强 | S0/S1 |
| 性能悬崖点 | `INSERT` 唯一检查全表 scan（注释承认 O(n²)）；`SHOW TABLE STATUS` 全表 scan 计数；HashAgg 默认不 spill | S2 / D5,D7 |

## 去模拟化 / 改进优先级

1. **AU-013**：把 EXPLAIN 排版标记从 `pushed` 执行字段拆出（独立展示侧字段或 `ExplainInfo` 计算），执行器不再按字符串前缀过滤；索引范围改由 planner 以结构化节点下发。
2. **AU-012（已修复，ADR-0015）**：明确单机 KV 默认 + Cop RPC 显式 opt-in；真实 rows_meta handle、错误传播/Region 重试；BatchCop/MPP 显式拒绝。
3. **AU-014 / AU-015 / AU-016 / AU-004 横切**：逐步引入流式 chunk 迭代与并行 partial agg，替换全量物化。
4. **AU-017**：统计类 SHOW 改为读取统计元数据，去除固定占位列。
5. **性能悬崖**：`INSERT` 唯一检查改走索引 point get；`SHOW TABLE STATUS` 改走统计。
