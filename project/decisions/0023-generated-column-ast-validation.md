# ADR-0023: 生成列表达式校验改为 AST 遍历（AU-021 部分）

- 状态：**accepted**
- 日期：2027-01-01
- 关联：AU-021；`project/reports/rewrite-audit/rewrite-audit-report.md` §5.4；ADR-0016、ADR-0017、ADR-0021

## 背景

`pkg/ddl/create_table.rs` 的 `validate_generated_expr` 在解析表达式之前先对原始
表达式文本做不区分大小写的子串/词法扫描（`calls_function` +
`mentions_identifier`）来判定 TiDB `checkIllegalFn4Generated` 的禁用函数与变量：

- 会把合法列名/字符串字面量中包含 `user`、`version`、`database`、`rand()` 等
  文本的生成列表达式误报为 3102；
- 黑名单仅列出 25 个函数，缺少 TiDB
  `expression.IllegalFunctions4GeneratedColumns` 中的 `utc_*`、`unix_timestamp`、
  `benchmark`、`sleep`、`master_pos_wait`、`name_const`、`setvar`、`getvar`、
  `values`、`encrypt`、`json_merge`、`release_all_locks` 等；
- 用户变量 `@v`/`@@sysvar`、子查询、窗口函数、行值未按 TiDB
  `illegalFunctionChecker` 的 AST 规则校验（部分仅靠解析后 `if let Ok` 忽略失败）；
- `validate_generated_auto_increment` 还用文本扫描判断是否引用自增列，同样存在
  注释/字面量误判。

## 决策

1. **先解析、再遍历 AST**：`validate_generated_expr` 返回解析后的 `ExprNode`，由
   `sealdb_parser::sqlparser_bridge::lower::parse_expr` 统一解析一次；所有禁用函数、
   变量、聚合、行值、窗口函数与 `CAST(... AS ARRAY)` 判定均在 AST 上进行。
2. **对齐 TiDB `illegalFunctionChecker`**：
   - 函数黑名单扩展为 TiDB
     `IllegalFunctions4GeneratedColumns` 全集；`FuncCallExpr` 名称大小写不敏感匹配，
     同时识别 `internal::VAR_READ`/`VAR_ASSIGN`；
   - `ColumnNameExpr` 名称以 `@` 开头视为用户变量/系统变量（`@v`、`@@var`），
     返回 3102；
   - 子查询节点（`Exists`/`InSubquery`/`ScalarSubquery`/`QuantifiedCmp`）返回 3102；
   - 聚合/`grouping()` 返回 1111；行值返回 3764
     （`ERR_GENERATED_COLUMN_ROW_VALUE_IS_NOT_ALLOWED`）；窗口函数返回 3593
     （`ERR_WINDOW_INVALID_WINDOW_FUNC_USE`）；随后检查数组 CAST 与内建参数个数，
     错误优先级与 TiDB 一致。
3. **复用 AST 收口引用检查**：
   - `validate_generated_auto_increment` 改用 `ExprNode::referenced_columns()` 判断
     是否引用自增列；
   - `alter.rs` 直接复用 `validate_generated_expr` 返回的 AST 调用
     `validate_generated_json_args`，删除 `ADD COLUMN` 路径的重复解析；
   - `validate_generated_expr` 不再忽略解析失败（语法/内部函数错误直接返回），与
     `validate_generated_column_refs` 的解析行为一致。
4. **测试**：新增 `generated_expr_checks_disallowed_functions_and_variables_on_ast`
   与 `generated_expr_allows_identifiers_and_literals_containing_function_words`
   单测，覆盖禁用函数、`@`/`@@` 变量、子查询、聚合、行值、窗口函数，以及列名
   `user`/`version`/`database` 与含 `rand() and @x` 的字符串字面量不得误报。

## 后果

### 正面

- 禁用函数/变量检查直接处理结构化 AST，不再受标识符、字符串字面量或注释内容影响。
- 黑名单与 TiDB `IllegalFunctions4GeneratedColumns` 对齐，补齐变量、子查询、
  行值与窗口函数的 3102/1111/3764/3593 错误码。
- 去掉了生成列表达式在文本扫描与 AST 解析之间的重复工作；`ALTER TABLE ADD COLUMN`
  路径减少一次 `parse_expr` 调用。

### 负面 / 代价

- 表达式解析失败现在会使生成列校验直接报错（此前会被 `if let Ok` 忽略并留待后续
  路径处理）；与 TiDB 解析期即拒绝非法表达式一致，但依赖旧宽容行为的自定义
  表达式需保证可被 parser bridge 解析。
- TiDB 对“未注册函数”的 3102 判定依赖 `expression.IsFunctionSupported`；SealDB
  仍由求值期 1305 兜底，未注册函数不在本次生成列校验中提前拒绝（需完整内建函数
  注册表后才能对齐）。
- CTAS 类型推导仍在 DDL 内实现、REORG/异步 job state 等 AU-021 余项保持 open。

## 备选方案

| 方案 | 结论 |
|---|---|
| 保留文本扫描并只扩充黑名单 | 仍无法避免列名/字面量误报，也无法识别 `@` 变量与子查询；不采用 |
| 在 parser lowering 阶段直接拒绝生成列非法函数 | 需要把生成列上下文传入 lowering，且 CHECK/索引表达式共享 lowering；DDL 语义校验留在 DDL 更贴近 TiDB |
| 为行值/窗口函数继续沿用 3102 | 与 TiDB 错误码不一致；本次补齐 3764/3593 常量 |

## 验证方式

- `cargo test -p sealdb-ddl --lib`（9/9，含新增 AST 校验单测）
- `cargo test --workspace --exclude sealdb-integrationtest`
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`
- `python3 project/scripts/audit_gate.py`
- `./tests/integrationtest/run-tests.sh -s memory -t executor/ddl` 与完整 memory
  255 套件回归

## 参考

- `pkg/ddl/create_table.rs`（`DISALLOWED_GENERATED_FUNCS`、`scan_generated_expr`、
  `validate_generated_expr`、`validate_generated_auto_increment`）
- `pkg/ddl/alter.rs`（`ADD COLUMN` 生成列 JSON 参数校验）
- `pkg/errno/errcode.rs`、`pkg/errno/errname.rs`（3764、3593）
- TiDB `pkg/ddl/generated_column.go` `checkIllegalFn4Generated` /
  `pkg/expression/function_traits.go` `IllegalFunctions4GeneratedColumns`
- `project/audit/cards/ddl/create_table.rs.md`、`project/audit/cards/ddl/alter.md`、
  `project/audit/ledger.md` AU-021
