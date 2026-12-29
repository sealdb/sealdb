# 包级审计结论：pkg/infoschema

- **审计日期**：2026-12-29（Phase 2 / Wave 3）
- **规模**：5 个 `.rs` 文件、9,053 行（`metric_tables.rs` 4,465、`tables.rs` 2,926）
- **Cards**：`metric_tables.md`（覆盖 `tables.rs`）

## 包级结论：`simplified`

- `metric_tables.rs`：TiDB `MetricTableMap` 的忠实静态数据移植（**S0 / faithful**）。
- `tables.rs`：`CLUSTER_*` 空表、`TIDB_INDEX_USAGE` 全零、`COLUMN_STATISTICS` 空表（S2）；`PROCESSLIST` 来自线程局部发布（S2）；`mysql.stats_fm_sketch` 行为按 golden 输出决定且 sketch 恒空（S3 倾向，AU-023）；`data_and_index_length` 复刻 TiDB 算法（S1）。
