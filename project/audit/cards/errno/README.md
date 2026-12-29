# 包级审计结论：pkg/errno

- **包/层级**：T3 · `pkg/errno`（3 文件 / 918 行：`errcode.rs` 540、`errname.rs` 326、`lib.rs` 52）
- **包级结论**：`faithful`（错误码常量/名称/SQLSTATE 与 `thiserror` 包装，属于 S0/S1 移植）
- **对照**：TiDB `pkg/parser/mysql` / `pkg/util/dbterror` / `pkg/errno`。
- **关键事实（E1）**：
  - `errcode.rs` 为 `i32` 常量表（含 `ERR_DB_CREATE_EXISTS=1007`、`ERR_NO_DB=1046`、`ERR_TTL_UNSUPPORTED_PK_TYPE=8153`、`ERR_AS_OF=8135` 等，含 TiDB 注释对应）。
  - `errname.rs` `name_of(code)` 大 `match` 映射错误名；`lib.rs` 导出 `Error { code, message }` 与 `name_of`/`sqlstate_of`，`#[error("[{code}] {message}")]`。
  - 无 DB 门控、无 env、无合成符号（基线扫描 0 命中）。
- **风险/缺口**：错误码集合为按需子集（540 行 vs TiDB 完整 errcode 表），未覆盖码会落入通用 `unknown error`；部分 errno 语义依赖调用方路径（AU-034 的 1305 报错即走通用路径）。
- **关联账本**：AU-034（错误码存在但函数未实现）。
- **审核记录**：2026-12-29 读全包源码与常量表头，建卡。
