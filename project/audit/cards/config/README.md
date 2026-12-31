# 包级审计结论：pkg/config

- **包/层级**：T3 · `pkg/config`（1 文件 / 107 行：`lib.rs`）
- **包级结论**：`simplified`（仅 store/PD 运行参数，无 TiDB 配置体系）
- **对照**：TiDB `pkg/config`（配置结构、toml 文件/环境变量/flag 覆盖、校验与默认值）。
- **关键事实（E1）**：
  - `lib.rs:5-11` 常量 `DEFAULT_PD_ENDPOINTS = "127.0.0.1:2379"`、`ENV_STORE`、`ENV_PD_ENDPOINTS`；`StoreKind` 仅 `Memory`/`Tikv` 两值（`:14-40`），`mocktikv`/`unistore` 别名映射到 `Memory`。
  - 文件头自述缺口：`Completeness wave: toml config file, unistore, TiFlash.`（`lib.rs:13`）。
  - 其余配置由环境变量/命令行读取（`cmd/tidb-server/main.rs:63-68`）。
- **影响**：D12（无 toml 配置文件/动态配置/完整参数校验）；与 TiDB 部署配置不完全兼容。
- **关联账本**：AU-012（已修复，ADR-0015；`--store tikv` 分支）、AU-020（Domain 单机默认）。
- **审核记录**：2026-12-29 读全包源码，建卡。
