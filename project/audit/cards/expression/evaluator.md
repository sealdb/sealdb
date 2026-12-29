# 审计卡：pkg/expression/evaluator.rs

- **包/层级**：T1 · `sealdb-expression`
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读 + E2 扫描，Phase 2 / Wave 1）
- **抽样依据**：文件大小（15,400 行，Top 7）、风险信号（3 个 ≥300 行函数、10 处 `__sealdb` 合成符号、5 处 `SEALDB_*`）
- **关联账本**：AU-004, AU-006, AU-008

> 说明：本卡为 **Wave 1 首轮定向精读**（合成函数/哨兵、线程局部状态、调试开关、求值入口），非全文件逐行覆盖。

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/expression/expression.go` + `builtin_*.go` + `scalar_function.go` | `pkg/expression/evaluator.rs`（15,400 行 / 451 个 `fn`） |
| 行数（非测试） | 分散在多个文件与内置函数实现 | 15,400 行（单文件集中求值 + 大量内建函数分派） |
| 关键类型 | `Expression` 接口、`Evaluator`、`EvalContext`、`builtinFunc` | `ExprNode`、`Datum`、`EvalContext`（会话态通过 TLS 访问） |
| 关键函数 | `eval`、`Eval`、`Refine`、`builtinFunc.eval` | `eval_expr`/`eval_*` 分派、`eval_function`（大 `match`）、`current_db_name` :614、`with_current_db` :604 |
| 调用链 | `executor → expression.Eval(row, ctx)` | `executor → evaluator 分派 → 按函数名 match` |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 数据结构 | 每个内置函数独立 `builtinFunc` 结构，带类型推导与常量折叠 | 单一文件内按函数名分派 + 共享辅助函数 | S1/S2 | 集中式实现，扩展新函数需改大文件 |
| 主流程/控制流 | 通用 `Expression.Eval` + 接口分派 | `match` 函数名 + `__SEALDB_*` 内部合成函数分支（:2887, :2900, :2914, :4457-4459, :10401） | S2 | 合成函数为 parser bridge / session 改写服务 |
| 错误分支 | 类型/溢出/截断错误码细化 | 同类错误返回 `sealdb_errno` | S1 | 全量错误语义对照待后续子卡 |
| 边界语义 | collation/charset/timezone/严格模式统一由 `EvalContext` | 通过线程局部（`CURRENT_DB`、`CURRENT_USER`、`CURRENT_ROLE`、`WINDOW_CONCURRENCY` 等 :568-580）传递会话态 | S2 | TLS 隐式状态使求值非纯函数，并发/重入语义需谨慎（每连接线程模型下可行） |
| 算法复杂度 | 行式/批式求值（TiDB 也有 Chunk 向量化路径） | 行式求值（标量逐行） | S2（待对照 `chunk` 使用） | 大表扫描表达式求值吞吐可能低于 TiDB Chunk 向量化 |

### 2.1 关键信号核实（E1）

- **合成内部函数**（生产可达，用户可见性需 parser 校验）：
  - `__SEALDB_GETVAR` :2887、`__SEALDB_ASSIGN` :2900、`__SEALDB_VARCOLL` :2914 —— 用户变量读写与 collation 载体，由 `session.rs`/`lower.rs` 改写生成；
  - `__SEALDB_TRIM_BOTH/LEADING/TRAILING` :4457-4459 —— `TRIM` 方向改写；
  - `__sealdb_interval` :10401 与 `rule_constant_fold.rs:115` 配合。
  这些是在表达式中传递语义的合成符号（同 AU-004 模式），若用户直接 `SELECT __SEALDB_GETVAR(...)` 是否被拒绝取决于 parser/评估器校验，需 E3/E4 验证。
- **会话态线程局部** :568-621：`CURRENT_DB` 由 `with_current_db` 注入；`explain`/`semi_join`/各规则通过 `current_db_name()` 读取（与 AU-001/AU-002 的门控耦合）。
- **调试 env**：`SEALDB_DEBUG_COL` :1953、`SEALDB_SEQ_DEBUG` :2792/:5617、`SEALDB_DEBUG_TZ` :11526/:11550，均为打印分支，不影响结果（P3）。
- **规模**：15,400 行 / 451 个 `fn`，函数名分派式内建实现集中在一个文件。

## 3. 性能设计评述（非语言本身）

- **算法/数据结构**：内建函数按名字符串 `eq_ignore_ascii_case` 分派（多处 `match`/字符串比较），TiDB 用 `builtinFunc` 虚表/类型化分派；高基数表达式逐行求值时字符串比较可能成为热点（Phase 4 profile 验证）。
- **执行模型**：当前见到的路径为逐行求值；TiDB v8.5 具有 Chunk 级向量化求值，SealDB 是否在 `pkg/util/chunk` 上向量化执行需在 Wave 2/4 确认。
- **资源与退化风险**：TLS 无跨线程并发问题（session 线程模型），但限制并行算子中会话态同步；大文件维护成本高。
- **实测证据**：待 Phase 4。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| 通过 `__SEALDB_*` 合成函数在表达式层传递改写语义（GETVAR/ASSIGN/VARCOLL/TRIM/interval） | `evaluator.rs:2887,2900,2914,4457-4459,10401` | S2 / D1,D8 | P2 | E1 |
| 会话状态通过线程局部隐式传递（`CURRENT_DB` 等） | `evaluator.rs:568-621` | S2 / D1,D2 | P3 | E1 |
| 调试 env 读取位于求值热路径（`SEALDB_DEBUG_*`/`SEALDB_SEQ_DEBUG`） | `evaluator.rs:1953,2792,5617,11526,11550` | S1 / D11,D7 | P3 | E1 |
| 15,400 行单文件集中表达求值 + 内建分派 | `evaluator.rs` 全文 | S2 / D11 | P3 | E1+E2 |

## 5. 结论

- **模块结论**：`simplified`
- **置信度**：中（合成函数、TLS、调试开关、规模已 E1 确认；内建函数语义与 collation/timezone/严格模式覆盖未全量对照）
- **未覆盖分支 / 下一步**：
  1. 核对 TiDB `builtin_*.go` 与 SealDB 内建函数覆盖矩阵（缺失/返回差异）。
  2. 验证用户能否直接调用 `__SEALDB_*` 合成函数（E3/E4）。
  3. 确认是否存在 Chunk/批式求值路径及向量化程度（关联 D5）。

## 6. 修复记录（2026-12-30，AU-007 / AU-008）

- 已删除求值热路径调试 env：`SEALDB_DEBUG_COL`、`SEALDB_SEQ_DEBUG`（`evaluator.rs`）、`SEALDB_DEBUG_TZ`；`memquota.rs` 同步删除 `SEALDB_MEM_DEBUG`。求值/内存配额路径不再读取调试环境变量。
- **AU-008（已修复）**：`evaluator.rs`/`session.rs`/`executor/builder.rs` 中用户变量与合成包装函数名的散落字面量统一改为 `sealdb_parser::ast::internal` 注册表常量；parser bridge 前置与降级双重拒绝用户直接调用内部合成函数（TiDB 兼容 1305 `ER_UNKNOWN_FUNCTION`）；`FuncCallExpr::restore` 补齐 TRIM/LIKE ESCAPE/CHAR USING/INTERVAL/@v/赋值还原，避免视图/生成列/诊断泄漏合成函数名。
