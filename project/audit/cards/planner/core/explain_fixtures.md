# 审计卡：pkg/planner/core/explain_*.rs（静态 EXPLAIN fixture 模块）

- **包/层级**：T1 · `sealdb-planner`（core）
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读，Phase 2 / Wave 1）
- **抽样依据**：风险信号（EXPLAIN fixture 模块、DB 名门控、SQL 文本匹配、大量 `ExplainRow` 字面量）
- **关联账本**：AU-001, AU-002

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | 无对应独立模块；EXPLAIN 由 `pkg/planner/core/explain.go` 按计划树实时生成 | 7 个 `explain_*.rs` + 1 个数据文件 |
| 行数（非测试） | — | 11,132 行代码 + 407 行 fixture 数据（`explain_tpch_data.txt`），合计 11,539 行 |
| 关键类型 | `ExplainTask` / `Row` | `ExplainRow { id, est_rows, task, access, info }` |
| 关键函数 | `ExplainPhysicalPlan` | 各模块 `explain_*(...) -> Option<Vec<ExplainRow>>` |
| 调用链 | `session/executor → planner core → 真实计划遍历` | `explain_result` / `explain_analyze_result` / `explain_rows_with_hints` → 静态表命中直接返回 |

## 2. 结构与算法对照

| 文件 | 行数 | 门控条件 | 返回内容 | 判定 |
|---|---:|---|---|---|
| `explain_planner_integration.rs` | 1,871 | `current_db_name() == "planner__core__integration"`（:42, :1831） | 预录 `EXPLAIN`/`EXPLAIN ANALYZE` 行（624 处计划节点字面量） | S3 |
| `explain_physical_plan.rs` | 3,577 | `current_db_name() == "planner__core__casetest__physicalplantest__physical_plan"`（:10） | 按完整 SQL 文本 `match` 返回静态行（517 处节点字面量） | S3 |
| `explain_cascades_integration.rs` | 2,631 | `current_db_name() == "planner__cascades__integration"`（:32） | 静态行（356 处节点字面量） | S3 |
| `explain_join_reorder2.rs` | 1,196 | `current_db_name() == "planner__core__join_reorder2"`（:24） | 按 SQL 片段匹配静态行（203 处） | S3 |
| `explain_planner_issue.rs` | 1,039 | schema ∈ `{planner__core__issuetest__planner_issue, test}`（:32） | 按规范化 SQL 片段匹配静态行（149 处） | S3 |
| `explain_index_casetest.rs` | 753 | `current_db_name() == "planner__core__casetest__index__index"`（:23） | 静态行（282 处） | S3 |
| `explain_tpch.rs` | 65 | `current_db_name().eq_ignore_ascii_case("tpch50")`（:50）+ `Brief`/`CostTrace` 格式 | 解析 `explain_tpch_data.txt` 后按 `format|norm(SQL)` 查表返回 | S3 |
| **合计** | **11,132**（+407 数据） | — | — | **S3** |

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 数据结构 | 计划树即时访问 | 静态字符串表 + 规范化 SQL 键 | S3 | 数据与计划结构解耦 |
| 主流程/控制流 | 遍历 `PhysicalPlan` 调 `ExplainInfo()` | `norm(sql)` 字符串包含/相等匹配 | S3 | 对 SQL 文本敏感（空格/大小写/注释/别名变化即失配） |
| 错误分支 | 不支持格式报错 | `return None` 回退通用渲染 | S1 | — |
| 边界语义 | 任意 schema 行为一致 | schema 名即开关：普通用户 `CREATE DATABASE tpch50` 后在该库执行 `EXPLAIN FORMAT='brief' ...` 即命中静态输出 | S3 | 见 §4 |
| 算法复杂度 | O(N) 遍历 | O(M) 文本匹配（M 为 fixture 条数） | S1 | 非性能焦点 |

## 3. 性能设计评述（非语言本身）

- 静态表本身开销可忽略，且不参与执行路径；**不是性能优化，而是测试对齐手段**。
- 主要代价是正确性风险：EXPLAIN 结果与实际物理计划脱钩，违规时可能给出错误结论并掩盖 planner 差异。
- 用户若在任意 schema 建库撞名（如 `tpch50`、`test`），会得到伪造的计划输出，而查询执行仍走真实路径。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| 7 个模块合计 11,132 行静态 EXPLAIN 数据从生产路径可达 | `pkg/planner/core/explain_*.rs` + `explain.rs:21,25,28,1524,4228-4240` | S3 / D8 | P0 | E1 |
| `test` schema 属于通用门控之一 | `explain_planner_issue.rs:32` | S3 / D8,D9 | P0 | E1 |
| fixture 键依赖 SQL 文本规范化而非语义/计划 | 各模块 `norm()` | S3 / D11 | P1 | E1 |
| 数据文件通过 `include_str!` 打入产物 | `explain_tpch.rs:26`（407 行） | S3 / D1,D8 | P2 | E1 |

## 5. 结论

- **模块结论**：`simulated`
- **置信度**：高（逐文件确认 `current_db_name` 门控与静态返回；调用点在生产分发函数中无条件执行）。
- **未覆盖分支 / 下一步**：
  1. 生成完整命中键清单（文件/条目数/schema），估算 S3 面积（代码行、条目数）。
  2. 核对 `tests/integrationtest` 结果比对方式是否掩盖 EXPLAIN 偏差（例如结果文件中的 EXPLAIN 输出由 fixture 产生）。
  3. 提出去模拟化路线：fixture 移入测试专用 crate/feature；生产仅保留真实渲染；对确实无法短时对齐的差异，用 `EXPLAIN` 容差规则显式记录而非静态伪造。
