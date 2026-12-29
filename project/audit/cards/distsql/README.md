# 包级审计结论：pkg/distsql

- **包/层级**：T1 · `pkg/distsql`（6 文件 / 78 行；`distsql.rs`、`select.rs`、`request_builder.rs`、`select_result.rs`、`context/mod.rs`、`lib.rs`）
- **包级结论**：`simplified`（壳包：仅构建 CopTask 载荷并 re-export `sealdb_store` 编解码，DistSQL 调度/执行在 `pkg/store` 与 `pkg/executor`）
- **对照**：TiDB `pkg/distsql/*.go` 2,480 行（任务构建、SelectResult 消费、统计/索引/analyze 等）；SealDB 为薄转发层。
- **关键事实（E1）**：
  - `select.rs:12-31` `build_table_select_tasks` 直接转发 `sealdb_store::build_table_scan_tasks`（`pd_endpoints`/`start_ts`/`table_id`/`columns`/`selection`/`limit`）。
  - `request_builder.rs:3`、`select_result.rs:3-6`、`distsql.rs:3-4` 均为 `pub use` 转发；`context/mod.rs` 为 1 行空模块。
  - 无独立任务调度器、无 SelectResult 拉取/统计/重试逻辑（由 `executor::cop_client` 承接，见 `cards/executor/cop_client.md`，关联 AU-012）。
- **风险/缺口**：包体量与 TiDB 差距大（78 vs 2,480 行；D1/D12），属于“壳文件”典型；真实 DistSQL 请求构建逻辑下沉到 `pkg/store/copr`（`dag.rs` 473 行、`batch_coprocessor.rs` 231 行、`mpp_exchange.rs` 445 行）。
- **关联账本**：AU-012；`cards/executor/cop_client.md`。
- **审核记录**：2026-12-29 读全包源码，建卡。
