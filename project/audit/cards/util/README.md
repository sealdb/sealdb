# 包级审计结论：pkg/util

- **包/层级**：T1 · `pkg/util`（27 文件 / 3,117 行；对照 TiDB `pkg/util` 291 文件 / 82,359 行，行数比 0.04×）
- **包级结论**：`simplified`（按覆盖率口径，非逐文件精读）
- **覆盖**：自动扫描 100% 文件；基线 `0` DB 门控、`0` 合成符号、`0` env；重点 `codec`/`collate` 通过 planner/expression/meta 卡片间接验证。
- **已知事实**：
  - 无独立 `util/ranger` 包（AU-009，ranger 前缀子集内嵌 `planner/core/access_range.rs`）。
  - `pkg/util/collate` 输出 `CollateMode` 被 meta/expression/partition 裁剪复用；`keyword_at` 经 parser bridge 在每语句热路径被 profile 命中（`phase-4/sealdb_point_sample.txt`）。
  - `pkg/util/chunk` 存在 `row_in_disk.rs` 但执行器多为全量 `Vec<Vec<Datum>>`（AU-015）。
- **缺口**：TiDB `util/ranger`、`util/math`/`histogram`、部分编码/排序工具未移植；大规模对照行数仅 4%，需在后续持续补测。
