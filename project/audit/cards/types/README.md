# 包级审计结论：pkg/types

- **包/层级**：T1 · `pkg/types`（5 文件 / 4,775 行）
- **包级结论**：`faithful`
- **覆盖**：`datum.rs`（1,648 行）精读卡片 `cards/types/datum.md`
- **关键发现**：
  - `Datum` 变体、cast/compare、浮点/JSON/YEAR/BIT 语义与 errno 对照 TiDB，核心路径未见门控/模拟信号（S0/S1）。
  - 轻微风险：`compare` 部分分支 clone `Datum`；`cast` 为 ~500 行单函数（P3）。
  - 未全量对照 Decimal 精度/舍入、Time 非法值等所有 EvalType 分支（下一步）。
