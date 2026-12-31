# 审计卡：pkg/ddl/create_table.rs

- **包/层级**：T1 · `sealdb-ddl`
- **审计日期**：2026-12-29
- **审计人**：agent（E1 定向精读 + E2 扫描）
- **抽样依据**：Wave 3 队列；4,435 行；`__sealdb_default_expr__nextval` 哨兵信号
- **关联账本**：AU-004, AU-021

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/ddl/ddl_api.go`（`buildTableInfo` / `checkColumn` / `checkConstraint` / `checkDefaultValue`）、`pkg/meta/model` | `pkg/ddl/create_table.rs`（4,435 行） |
| 关键函数 | `buildTableInfoWithCheck`、`checkDefaultValue`、`buildTableInfoWithStmt`（CTAS）、`checkGeneratedColumn` | `build_table_info`（:1895）、`build_table_info_with_defaults`（:1990）、`is_sequence_default_expr`（:1069）、`validate_generated_expr`、`normalize_check_expr`（:2900）、`columns_from_select_scoped`（:3375，CTAS） |
| 上下文 | 建表字段/索引/约束/分区/默认值/生成列/外键/检查约束校验 | 类似，但大量手写解析/校验辅助函数（约 50 个私有 fn） |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 默认值校验 | `checkDefaultValue` 按列类型转换并抛 truncation/overflow，与 sql_mode 无关 | `validate_default_literal`、`quoted_numeric_default`（:1518）、`normalize_duration_default`、`is_invalid_temporal_default`、`allow_invalid_calendar_default` 等逐类型手写 | S1 | 注释明确对标 `checkDefaultValue`（:1063-1068） |
| 生成列 | 表达式解析 → 编译；静态禁止函数清单在 expression/planner | 已按 ADR-0023 改为 `parse_expr` 后 AST 遍历（`scan_generated_expr`）；禁用函数黑名单对齐 TiDB `IllegalFunctions4GeneratedColumns`，识别 `@`/`@@` 变量、子查询、聚合、行值（3764）、窗口（3593）与数组 CAST | S1 | 原字符串级检查（`calls_function`/`mentions_identifier`）已删除，避免列名/字面量误报 |
| 检查约束 | 表达式 AST 校验 | `normalize_check_expr`（:2900）、`check_expr_is_boolean`（:2815）、`check_expr_fully_parenthesized`（:2858）、`check_expr_text_has_variable`（:2736 文本级） | S1/S2 | 部分校验基于表达式**文本**而非 AST |
| 序列默认值 | planner/expression 处理 `nextval` | `ColumnDefault { text, is_expr }` 结构化传递表达式默认语义；`is_sequence_default_expr`（:1069-1080）直接对真实表达式文本做 `nextval(` 前缀匹配，不再剥离哨兵 | S1 | AU-004 哨兵已在 ADR-0021 消除 |
| CTAS | `CREATE TABLE ... AS SELECT ...` 走 planner + 执行 | 自实现 `select_sources`/`lookup_select_column`/`type_name_from_expr`/`type_name_from_datum` 推导列类型（:3375-3763） | S2 / D1 | 与 planner 类型推导逻辑重复且可能不一致 |
| 分区/外键/索引 | 由 job 状态机创建 | 建表时同步构造 `TableInfo`，分区校验调 `partition.rs` | S2 | 见 AU-020/021 |
| 错误码 | MySQL errno 对齐 | 导入 50+ errno 常量，提示文案对齐 | S1 | 细节移植度高 |

### 2.1 关键信号核实（E1）

- `create_table.rs:43`：`const DISALLOWED_GENERATED_FUNCS: &[&str]` 静态黑名单（约 25 个函数名）。
- `create_table.rs:206`：`fn calls_function(expr: &str, name: &str) -> bool` —— 基于文本子串/词法扫描。
- `create_table.rs:1069-1080`：`is_sequence_default_expr` 读取真实表达式文本（仅跳过可选外层括号）匹配 `nextval(`；`DEFAULT_EXPR_MARKER` 已删除（ADR-0021）。
- `create_table.rs:2736`：`check_expr_text_has_variable` 文本校验。

## 3. 性能设计评述（非语言本身）

- 建表集中在一次域锁内完成，校验为 O(列数 × 表达式文本长度)；无热点。
- CTAS 通过手工类型推导再执行 INSERT 路径，可能造成与 planner 推导不一致（正确性大于性能问题）。
- `calls_function` 等文本扫描最坏 O(表达式长度 × 黑名单长度)，量级可忽略。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| 序列默认值依赖 `DEFAULT_EXPR_MARKER` 文本前缀哨兵识别（已修复，ADR-0021） | `create_table.rs:1069-1080` | S2 / D1 | P2 | E1 |
| 生成列禁用函数、变量检测部分基于表达式文本而非 AST | `create_table.rs:206,226,2736` | S2 / D1 | P2 | E1 |
| CTAS 列类型推导在 DDL 内重复实现（`type_name_from_expr`/`lookup_select_column`） | `create_table.rs:3375-3763` | S2 / D1 | P2 | E1 |
| 建表实际同步执行（无 job 队列） | `domain.rs:1201-1245` | S2 / D10 | P1 | E1（AU-020） |

## 5. 结论

- **模块结论**：`simplified`
- **置信度**：中（4,435 行中重点路径已读；逐错误码/逐类型默认值细则未与 TiDB 全量对拍）
- **未覆盖分支 / 下一步**：抽取默认值/生成列/检查约束样例与 TiDB 做差分（Phase 4）。

## 6. 修复记录（2026-12-31，AU-004 / AU-021 部分，ADR-0021）

- `ColumnDef.default` 与 ALTER 默认值改为结构化 `ColumnDefault { text, is_expr }`；建表/加列/改列路径直接读取 `is_expr` 与 `text`，删除 `__sealdb_default_expr__` 文本前缀剥离；`is_sequence_default_expr` 仅识别真实 `nextval(` 文本。新增单测 `default_clauses_carry_structured_expr_flag`。

## 7. 修复记录（2027-01-01，AU-021 部分，ADR-0023）

- 删除 `validate_generated_expr` 的表达式文本扫描（`calls_function`/`mentions_identifier`），改为先 `parse_expr` 一次后由 `scan_generated_expr` 遍历 AST：禁用函数黑名单扩展为 TiDB `IllegalFunctions4GeneratedColumns` 全集；`ColumnNameExpr` 名称以 `@` 开头视为用户/系统变量；子查询节点返回 3102；聚合/`grouping()` 返回 1111；行值返回 3764（新增 `ERR_GENERATED_COLUMN_ROW_VALUE_IS_NOT_ALLOWED`）；窗口函数返回 3593（新增 `ERR_WINDOW_INVALID_WINDOW_FUNC_USE`）；随后检查数组 CAST 与内建参数个数，优先级对齐 TiDB `checkIllegalFn4Generated`。
- `validate_generated_expr` 改为返回已解析 `ExprNode`，`alter.rs` 的 `ADD COLUMN` 直接复用该 AST 调用 `validate_generated_json_args`，删除重复解析；`validate_generated_auto_increment` 改用 `ExprNode::referenced_columns()`，不再做文本标识符扫描。
- 新增单测 `generated_expr_checks_disallowed_functions_and_variables_on_ast`、`generated_expr_allows_identifiers_and_literals_containing_function_words`。
- 残余：CTAS 类型推导仍在 DDL 内重复实现；TiDB 对未注册内建函数的 3102 预检需完整函数注册表后再对齐。
