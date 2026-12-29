# 包级审计结论：cmd/tidb-server

- **包/层级**：T3 · `cmd/tidb-server`（1 文件 / 120 行：`main.rs`）
- **包级结论**：`simplified`（CLI 子集：解析/单条执行/监听，无配置文件/多实例管理）
- **对照**：TiDB `cmd/tidb-server`（flag/toml、实例生命周期、信号处理、profiling 等）。
- **关键事实（E1）**：
  - `main.rs:11-32` `Cli` 仅支持 `--parse`、`--ast-json`、`--execute`、`--listen`、`--sql`、`--store`、`--pd` 与子命令 `Parse`/`Execute`；`:36-60` `run()` 按顺序分派。
  - 存储后端选择经 `sealdb_store::open(cfg)`（`:72-75`）；监听模式转交 `pkg/server::serve`。
  - 无 `--config` toml、无 metrics/status HTTP、无信号优雅退出编排（见 `cards/server/README.md`，AU-031）。
- **影响**：D10/D12；部署面与 TiDB 不一致，但回归测试与本地基准均通过该 CLI 启动，行为可复现。
- **关联账本**：AU-012、AU-031。
- **审核记录**：2026-12-29 读全包源码，建卡。
