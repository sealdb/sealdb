# 包级审计结论：pkg/parser

- **审计日期**：2026-12-29（Phase 2 / Wave 4）
- **规模**：`pkg/parser` 共 14 个 `.rs` 文件、约 41k 行（`sqlparser_bridge/lower.rs` 25,778；`ast/*` 6,261；`parser.rs` 2,535）
- **Cards**：`lower.md`、`ast_ddl.md`

## 包级结论：`simplified`

- **解析架构替换**：未移植 TiDB goyacc 文法，而是 `sqlparser-rs` + 25,778 行 lowering + **88 个生产 `rewrite_*`（含辅助）** + 16 个 `SHOW_*_SCHEMA` 伪 schema 常量 + 6 个 `SET NAMES` 占位语句 + 多个合成函数名（AU-025，S2，P1）；原 2 块 16 个 `thread_local!` 静态状态已于 2026-12-31 收敛为显式 `ParseContext`（ADR-0018），`parser.rs` 的 8 组会话模式 `thread_local!` 亦于同日迁入 `ParseContext`（ADR-0022）；`rewrite_*`/伪 schema 协议仍待阶段 2/3 收敛。
- **AST 耦合**：`TableName` 等节点混入 planner/executor 状态字段，`SelectField::orig_text` 等携带原文文本（AU-026，S2，P2）。
- **风险点**：文本改写对注释/引号/MySQL 特殊语法的正确性、错误位置还原、解析常数开销。
