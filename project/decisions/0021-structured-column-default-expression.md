# ADR-0021: 结构化列默认值表达式与哨兵消除（AU-004 / AU-021 部分）

- 状态：**accepted**
- 日期：2026-12-31
- 关联：AU-004、AU-021；`project/reports/rewrite-audit/rewrite-audit-report.md` §5.4；ADR-0014、ADR-0018

## 背景

parser bridge 在降低 `DEFAULT` 子句时，为区分“逐行求值的表达式默认”与“固定字面量默认”，
曾把内部哨兵 `DEFAULT_EXPR_MARKER`（`__sealdb_default_expr__`）拼进
`ColumnDef.default: Option<String>` 的文本前缀。DDL 建表、改表与插入执行器随后必须
反复按该文本前缀剥离哨兵，才能恢复 TiDB `ColumnInfo.DefaultIsExpr` 语义；表达式文本
本身也被污染，属于跨层“哨兵/合成符号”模式（AU-004），同时让 DDL 默认值校验/序列默认
值识别依赖字符串协议（AU-021）。

## 决策

1. **AST 使用结构化默认值类型**：
   - `pkg/parser/ast/ddl.rs` 新增 `ColumnDefault { text: String, is_expr: bool }`，
     `is_expr` 对应 TiDB `ColumnInfo.DefaultIsExpr`；`restore()` 在 `is_expr` 时自动加回
     括号，AST 文本不含任何哨兵。
   - `ColumnDef.default`、`AlterTableSpec::ChangeColumn.default`、
     `ModifyColumn.default` 与 `AlterColumnDefault.default` 由 `Option<String>` 改为
     `Option<ColumnDefault>`。
2. **parser lowering 直接产出布尔语义**：
   - `lower.rs` 的 `default_value_text` 返回 `ColumnDefault`；裸函数调用或带括号的
     表达式默认设置 `is_expr = true`，裸 `CURRENT_TIMESTAMP`/`CURRENT_DATE` 等时间默认
     保持 `is_expr = false` 的字面量路径。
   - 删除 `DEFAULT_EXPR_MARKER` 及全部前缀注入逻辑；`lower_add_column_default`、
     `lower_column_option_default` 同步返回结构化类型。
3. **DDL 与执行器消费结构字段**：
   - `create_table.rs` 建表、`alter.rs` 的 `ADD/MODIFY/CHANGE/ALTER COLUMN` 与
     `executor/insert.rs` 默认值路径直接读取 `ColumnDefault.is_expr` / `.text`，删除
     `strip_prefix(DEFAULT_EXPR_MARKER)` 等哨兵剥离代码；序列默认值识别
     `is_sequence_default_expr` 只接受真实表达式文本（跳过可选外层括号后匹配
     `nextval(`）。
4. **测试与边界**：新增 `sealdb-ddl` 单测
   `default_clauses_carry_structured_expr_flag`，覆盖建表/`ADD COLUMN`/`ALTER COLUMN
   SET DEFAULT` 的字面量、`CURRENT_TIMESTAMP`、`nextval` 与括号函数默认值；同步移除
   `ast/internal.rs` 中针对哨兵函数名的旧断言。

## 后果

### 正面

- 列默认值的“表达式 vs 字面量”成为 AST 一级语义，不再依赖魔术字符串；
  `DefaultIsExpr` 在 parser → DDL → `ColumnInfo` → 执行器链路上无损传递。
- 默认值 SQL 文本不再泄漏 `__sealdb_*` 前缀，`SHOW CREATE TABLE`/恢复与下游校验看到
  的都是 TiDB 恢复格式。
- URL/注释/标识符中碰巧出现旧前缀文本时不再被误判为表达式默认。

### 负面 / 代价

- AST 公共结构变更，所有构造/匹配 `ColumnDef.default` 与 ALTER 默认值变体的代码都必须
  适配结构化类型（本次已同步 DDL、executor、parser 测试）。
- 其它 parser bridge 合成符号（`__sealdb_bang`/`__sealdb_charset`/`__sealdb_interval*`、
  伪 schema 占位等）与 planner/executor 哨兵族不属本次范围，AU-004/AU-025 仍保持 open。

## 备选方案

| 方案 | 结论 |
|---|---|
| 保留 `Option<String>` 并在 DDL 用哨兵前缀判断 | 继续在多层重复字符串协议，未消除根因；不采用 |
| 直接改为 `Option<ExprNode>` | 需要把可执行表达式 AST 提前带入 `ColumnDef` 并改变 `Eq/PartialEq`/restore 设计，改动面更大；先用 `text + is_expr` 对齐 TiDB meta 模型 |
| 仅在 parser 侧剥离哨兵后再置位 | 仍需哨兵传递到 DDL；不能覆盖 `AlterTableSpec` 路径 |

## 验证方式

- `cargo test -p sealdb-ddl --lib precise_type_tests::default_clauses_carry_structured_expr_flag`
- `cargo test --workspace --exclude sealdb-integrationtest`（parser 93、planner 70、
  ddl 7、domain 11、executor 31、expression 28、session 140 等全部通过）
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`
- `python3 project/scripts/audit_gate.py`（`db_gates=0 schema_const_gates=0
  include_str_files=0`）
- `./tests/integrationtest/run-tests.sh -s memory`（255/255）

## 参考

- `pkg/parser/ast/ddl.rs`、`pkg/parser/sqlparser_bridge/lower.rs`
- `pkg/ddl/create_table.rs`、`pkg/ddl/alter.rs`、`pkg/executor/insert.rs`
- `project/audit/cards/ddl/create_table.rs.md`、`project/audit/cards/ddl/alter.md`、
  `project/audit/cards/parser/lower.md`、`project/audit/ledger.md` AU-004/AU-021
- ADR-0014、ADR-0018
