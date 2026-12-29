# 包级审计结论：pkg/tablecodec

- **包/层级**：T1 · `pkg/tablecodec`（2 文件 / 438 行，4 个测试；TiDB 对应 2 文件 / 2,103 行，行数比 0.21×）
- **包级结论**：`simplified`
- **覆盖**：自动扫描 100% 文件；键编码语义经 `cards/types/datum.md`、`meta` 与 `executor/point_get` 调用链间接验证。
- **已知事实**：
  - 无 DB 门控/合成符号/env；行键/索引键编码为 TiDB 编码的子集，主要覆盖本仓库执行器所需 handle/index 键。
  - 与 TiDB 完整 tablecodec（含聚簇/公共 handle、分区前缀、索引列 restore 等）相比覆盖面小，部分高级特性由 planner/executor 内联处理（见 AU-014 的覆盖索引还原简化）。
- **下一步**：补全按 TiDB `tablecodec` 单元测试目录的差分验证（E3/E4）。
