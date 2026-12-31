# ADR-0022: 解析会话模式与 ANSI_QUOTES 显式上下文（AU-025 阶段 2）

- 状态：**accepted**
- 日期：2026-12-31
- 关联：AU-025、AU-019；`project/reports/rewrite-audit/rewrite-audit-report.md` §5.4；
  ADR-0018

## 背景

ADR-0018 把 `lower.rs` 的 2 块 `thread_local!`（16 个槽位）收敛为显式
`ParseContext`，但 `parser.rs` 仍保留 8 组按会话模式发布的线程局部状态：
`HIGH_NOT_PRECEDENCE`、`ORACLE_MODE`、`NO_ZERO_DATE`/`NO_ZERO_IN_DATE`、
`ALLOW_DERIVED_WITHOUT_ALIAS`、`DERIVED_UPDATE_ALIASES`、
`PRESERVE_IN_LIST`、`CLIENT_CHARSET` 与 `ANSI_QUOTES`。会话在语句解析前
逐条发布这些旗标，或通过 `with_*` 临时切换；并发/嵌套解析或异常路径可能
互相污染，且调用关系不可从签名审查。执行器 `ShowExec` 还反向读取
`parser::ansi_quotes()` 线程局部来渲染 `SHOW CREATE TABLE`。

## 决策

1. **解析期会话模式全部并入显式 `ParseContext`**：
   - `ParseContext` 新增 `high_not_precedence`、`oracle_mode`、`no_zero_date`、
     `no_zero_in_date`、`client_charset`、`allow_derived_without_alias`、
     `preserve_in_list`、`derived_update_aliases` 槽位，并提供对应公开 setter
     （`set_high_not_precedence`、`set_oracle_mode`、`set_zero_date_modes`、
     `set_client_charset`、`set_allow_derived_without_alias`、
     `set_preserve_in_list`）。
   - `lower.rs` 所有读取点改为消费 `&ParseContext`：
     `parse_sql_with_context` 解码文本、`lower_select` 的 Oracle 重复别名检测、
     `lower_table`/`lower_typed_string`、`if/delete` 绑定语法、`NOT ... BETWEEN`
     与一元 `IN` 折叠；`UPDATE` 逗号连接改写记录的派生表别名直接写入上下文，
     `lower_update` 消费后清空，`parse_sql_with_context` 开始解析时重置。
   - `lower_from` 对无别名派生表的临时宽松解析改为保存/恢复上下文位，
     不再使用线程局部 `with_allow_derived_without_alias`。
   - 删除 `pkg/parser/parser.rs` 中全部 8 组 `thread_local!` 及相关
     `set_*`/`with_*` 函数；`pkg/parser/lib.rs` 移除对应重导出。会话改为在
     `Session::execute_all` 创建 `ParseContext` 并按当前 `sql_mode` /
     `character_set_client` 配置；`CREATE/DROP/SET BINDING` 与 binding key
     解析各自创建带 `preserve_in_list`（及 `CREATE BINDING` 的
     `allow_derived_without_alias`）的显式上下文。
2. **`ANSI_QUOTES` 改为执行期 SQL mode 读取**：
   - 删除 `parser.rs` 的 `ANSI_QUOTES` 线程局部；`ShowExec::render_create_table`
     通过 `sealdb_expression::sql_mode_flag("ANSI_QUOTES")` 读取当前语句执行
     上下文的 `with_sql_mode` 范围（默认关闭），不再由会话解析前发布。

## 后果

### 正面

- `pkg/parser` 生产代码不再含任何 `thread_local!` 会话/解析状态；解析模式
  完全由调用方持有的 `ParseContext` 决定，可并发解析且嵌套/错误路径不串味。
- `ShowExec` 的 ANSI_QUOTES 输出由执行期 SQL mode 驱动，避免解析阶段与执行
  阶段跨线程/嵌套时状态脱节。
- 新增单测 `test_parse_context_carries_session_modes_without_thread_locals`
  锁定零日期拒收、单元素 `IN` 保留、绑定别名宽松解析与
  `HIGH_NOT_PRECEDENCE` 的上下文隔离。

### 负面 / 代价

- 会话解析入口必须记得按 `sql_mode`/client charset 配置上下文；遗漏会退回
  默认模式（已由统一入口与单测覆盖）。
- 文本改写桥接的 88 个生产 `rewrite_*`、伪 schema / `SET NAMES` 占位协议
  仍在，AU-025 仍为 partial，阶段 2 的共享词法收敛与阶段 3 dialect 评估
  按 ADR-0018 继续。

## 备选方案

| 方案 | 结论 |
|---|---|
| 继续用 `thread_local!` + 逐条恢复 | 无法解决同线程嵌套/并行污染，且签名不可见；不采用 |
| 把 `ANSI_QUOTES` 作为 `ExecutorBuilder` 参数贯穿 | 需扩展 builder 签名与大量测试调用点；`with_sql_mode` 已覆盖整条执行链，直接读 SQL mode 更贴合 TiDB `SessionVars` 语义；不采用 |

## 验证方式

- `cargo test -p sealdb-parser --lib test_parse_context`（2/2）。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、
  `cargo test --workspace --exclude sealdb-integrationtest`。
- `./tests/integrationtest/run-tests.sh -s memory`（255/255，含
  `ddl/db_partition`、`executor/show`、`executor/grant`）。
- `python3 project/scripts/audit_gate.py`。

## 参考

- `pkg/parser/parser.rs`、`pkg/parser/lib.rs`、
  `pkg/parser/sqlparser_bridge/lower.rs`、`pkg/session/session.rs`、
  `pkg/executor/show.rs`
- `project/audit/ledger.md` AU-025、`project/audit/cards/parser/lower.md`、
  `project/audit/cards/session/session.md`、`project/audit/cards/executor/show.md`
- `project/reports/rewrite-audit/rewrite-audit-report.md` §5.4、ADR-0018
